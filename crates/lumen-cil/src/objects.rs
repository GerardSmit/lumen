//! The object model on the runtime (P1-1): allocation of objects, arrays, strings and boxes,
//! field and element access in the CoreCLR layout, casting, boxing, virtual lookup and the
//! `System.Type` objects. The extension ops of `extops` (`160..=175`) run these; natives use
//! them through [`Runtime`].
//!
//! Memory facts (see `heap.rs`): a reference is the address of the method table word, fields are
//! addressed from `reference + 8`, an array is `[MT][u32 length][u32 padding][elements]`, a string
//! `[MT][i32 length][u16 chars][NUL]`. Every access in this module goes through
//! [`Obj::at`](crate::heap::Obj::at) / [`Obj::body`](crate::heap::Obj::body), so large bodies that
//! live outside their slot are handled.

mod literals;
pub(crate) use literals::Literal;

use std::collections::HashMap;

use lumen_vm::bytecode::{Insn, Lang};
use lumen_vm::heap::Gc;

use crate::heap::{alloc_md_array, alloc_object, alloc_string, alloc_sz_array, payload, ref_word, value_of_word, Obj};
use crate::runtime::{RtExc, Runtime, VmThread};
use crate::types::{FieldId, MethodId, MethodTable, Prim, Store, TypeId, TypeKind};
use crate::value::Value;

type R<T> = Result<T, Value>;

/// A CIL tail argument pack starts with one traced slot. Forward just
/// this set, never the whole pack with the previous argument copies.
pub(crate) fn tail_pins(owner: &Value) -> Value {
    let Some(o) = obj_of(owner).filter(|o| o.is_managed()) else { return Value::Null };
    if o.method_table().ref_offsets().first() != Some(&0) {
        return Value::Null;
    }
    // SAFETY: this is a traced reference slot, held by the current frame.
    unsafe { load(o.body(), Store::Ref) }
}

/// Per-FieldInfo state. Cache only the closed signature and storage kind
/// after class initialization. Receivers and statics are resolved afresh.
#[derive(Clone, Copy)]
pub(crate) struct FieldView {
    pub key: (FieldId, TypeId),
    pub accessor: Option<(TypeId, Store)>,
}

/// Object-model state of a runtime.
#[derive(Default)]
pub struct ObjRt {
    string_mt: Option<*const MethodTable>,
    strings: literals::Pool,
    type_objs: HashMap<TypeId, Value>,
    type_of_obj: HashMap<usize, TypeId>,
    /// Type descriptors remain valid for the life of this runtime, even
    /// after a load context asks to unload. No addresses enter a CIL image.
    pub(crate) type_memory: crate::corelib::mem::OwnedBlocks,
    /// Objects a returning method keeps alive for its caller (see [`Runtime::pin_op`]).
    transfer: Vec<Gc<Obj>>,
    /// The RuntimeMethodInfo of each method (by MethodId), so reflection returns one object per method.
    pub(crate) method_infos: HashMap<u32, Value>,
    /// The RtFieldInfo of each field (by FieldId), and the field each of those objects stands for (by object identity).
    pub(crate) field_infos: HashMap<(FieldId, TypeId), Value>,
    pub(crate) field_info_ids: HashMap<usize, FieldView>,
}

/// A struct return buffer and all the roots for a pending byref return
/// move together when a cleanup or another thread takes over the runtime.
#[derive(Default)]
pub(crate) struct ReturnState {
    pins: Vec<Gc<Obj>>,
    buffer: Vec<u64>,
}

impl ReturnState {
    pub(crate) fn swap(&mut self, rt: &mut Runtime) {
        std::mem::swap(&mut self.pins, &mut rt.objs.transfer);
        std::mem::swap(&mut self.buffer, &mut rt.vt.retbuf);
    }
}

// ---- field and element access ------------------------------------------------------------------

/// Read a value of storage kind `st` at `p` as a stack value.
///
/// # Safety
/// `p` addresses a stored value of that kind (an object body, an array element, a static).
#[inline]
pub unsafe fn load(p: *const u8, st: Store) -> Value {
    match st {
        Store::I1 => Value::i4(p.cast::<i8>().read_unaligned() as i32),
        Store::U1 => Value::i4(*p as i32),
        Store::I2 => Value::i4(p.cast::<i16>().read_unaligned() as i32),
        Store::U2 => Value::i4(p.cast::<u16>().read_unaligned() as i32),
        Store::I4 => Value::i4(p.cast::<i32>().read_unaligned()),
        Store::I8 => Value::I8(p.cast::<i64>().read_unaligned()),
        Store::R4 => Value::r4(p.cast::<f32>().read_unaligned()),
        Store::R8 => Value::R8(p.cast::<f64>().read_unaligned()),
        Store::NInt => Value::NInt(p.cast::<i64>().read_unaligned()),
        Store::Ptr => Value::Ptr(p.cast::<usize>().read_unaligned()),
        Store::Ref => value_of_word(p.cast::<usize>().read_unaligned()),
        Store::Struct => Value::Null,
    }
}

fn word_of(v: &Value) -> i64 {
    match v {
        Value::Ptr(p) => *p as i64,
        v => v.as_integer().unwrap_or(0),
    }
}

/// Store the stack value `v` at `p` as storage kind `st`; reference stores count the new target
/// and release the old one.
///
/// # Safety
/// As for [`load`], and `p` is writable.
#[inline]
pub unsafe fn store(p: *mut u8, st: Store, v: &Value) {
    match st {
        Store::I1 | Store::U1 => *p = word_of(v) as u8,
        Store::I2 | Store::U2 => p.cast::<u16>().write_unaligned(word_of(v) as u16),
        Store::I4 => p.cast::<i32>().write_unaligned(word_of(v) as i32),
        Store::I8 | Store::NInt | Store::Ptr => p.cast::<i64>().write_unaligned(word_of(v)),
        // A store at the same width must not round-trip a signaling NaN
        // through f64. Its bits are observable through Unsafe.BitCast.
        Store::R4 => p.cast::<f32>().write_unaligned(match v {
            Value::R4(x) => x.0,
            Value::R8(x) => *x as f32,
            _ => 0.0,
        }),
        Store::R8 => p.cast::<f64>().write_unaligned(v.as_float().unwrap_or(0.0)),
        Store::Ref => {
            let new = ref_word(v);
            if new != 0 {
                if let Value::Obj(g) = v {
                    Gc::increment_strong_count(Gc::as_ptr(g));
                }
            }
            let old = p.cast::<usize>().read_unaligned();
            p.cast::<u64>().write_unaligned(new as u64);
            if old != 0 {
                Gc::decrement_strong_count((old - crate::heap::REF_BIAS) as *const lumen_vm::heap::GcBox<Obj>);
            }
        }
        Store::Struct => {}
    }
}

/// Bits of a [`LDFLD`](crate::extops::LDFLD) / [`STFLD`](crate::extops::STFLD) aux word: the
/// offset (from the reference, or from the pointed-at value with [`FIELD_FROM_PTR`]) in the low
/// 22 bits, the storage kind above.
pub const FIELD_FROM_PTR: u32 = 1 << 30;

pub fn field_aux(offset: u32, st: Store, from_ptr: bool) -> Option<u32> {
    if offset >= 1 << 22 {
        return None;
    }
    Some(offset | (st as u32) << 22 | if from_ptr { FIELD_FROM_PTR } else { 0 })
}

#[inline(always)]
pub fn field_parts(aux: u32) -> (usize, Store, bool) {
    ((aux & 0x3f_ffff) as usize, Store::from_u8(((aux >> 22) & 0xf) as u8), aux & FIELD_FROM_PTR != 0)
}

/// Read the field `aux` ([`field_aux`]) of the object `g`.
pub fn read_field(g: &Gc<Obj>, aux: u32) -> Value {
    let (off, st, _) = field_parts(aux);
    // SAFETY: `aux` came from the layout of the object's type.
    unsafe { load((payload(g).ref_addr() + off) as *const u8, st) }
}

/// Write the field `aux` ([`field_aux`]) of the object `g`.
pub fn write_field(g: &Gc<Obj>, aux: u32, v: &Value) {
    let (off, st, _) = field_parts(aux);
    // SAFETY: as for `read_field`.
    unsafe { store((payload(g).ref_addr() + off) as *mut u8, st, v) }
}

/// The object a stack value refers to, if it is a managed object.
#[inline(always)]
pub fn obj_of(v: &Value) -> Option<&Obj> {
    match v {
        // SAFETY: `v` keeps the object alive; bodies are only mutated through raw pointers.
        Value::Obj(g) => Some(unsafe { payload(g) }),
        _ => None,
    }
}

/// UTF-16 chars of a string object.
pub fn chars_of(v: &Value) -> Option<&[u16]> {
    let o = obj_of(v)?;
    if !o.is_managed() || o.method_table().shape != crate::types::method_table::Shape::String {
        return None;
    }
    // SAFETY: a string's body holds `len` chars (plus the NUL).
    Some(unsafe { std::slice::from_raw_parts(o.body() as *const u16, o.len()) })
}

/// The text of a string object (lossy for unpaired surrogates).
pub fn text_of(v: &Value) -> Option<String> {
    chars_of(v).map(String::from_utf16_lossy)
}

/// The element `i` of array `o` as a stack value.
///
/// # Safety
/// `i < o.len()` and `st` is the array's element storage.
#[inline]
pub unsafe fn load_elem(o: &Obj, st: Store, i: usize) -> Value {
    load(o.body().add(i * st.size()), st)
}

/// # Safety
/// `i < o.len()` and `o` must be an array of managed references.
#[inline]
pub(crate) unsafe fn store_ref_elem(o: &Obj, i: usize, v: &Value) {
    store(o.body().add(i * Store::Ref.size()), Store::Ref, v);
}

impl Runtime {
    pub fn bad_program<T>(&mut self, why: impl Into<String>) -> R<T> {
        Err(self.exc(RtExc::InvalidProgram(why.into())))
    }

    pub fn lift<T>(&mut self, r: Result<T, String>) -> R<T> {
        r.map_err(|e| self.exc(RtExc::InvalidProgram(e)))
    }

    pub(crate) fn null_ref<T>(&mut self) -> R<T> {
        Err(self.exc(RtExc::NullReference))
    }

    #[cfg(feature = "jit")]
    pub(crate) fn has_pending_pins(&self) -> bool {
        !self.objs.transfer.is_empty()
    }

    /// Run a managed cleanup before transferring the just-returned result
    /// to the caller. The saved strong roots count during nested GC.
    pub(crate) fn preserving_return<T>(&mut self, cleanup: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let mut saved = ReturnState::default();
        saved.swap(self);
        let result = cleanup(self);
        if result.is_err() {
            saved.pins.clear();
        }
        saved.swap(self);
        result
    }

    pub(crate) fn transfer_pin(&mut self, owner: &Value) {
        if let Value::Obj(g) = owner {
            self.objs.transfer.push(g.clone());
        }
    }

    /// `XFER` and `ADOPT`: interior pointers keep their base object alive through pin registers
    /// of the frame that formed them; a method that can return such a pointer hands its pins to
    /// the caller, which adopts them into a pin register of its own.
    pub(crate) fn pin_op(&mut self, th: &mut VmThread, i: Insn, base: usize) -> R<()> {
        let a = base + i.a();
        if i.opcode() == crate::extops::TAIL_PINS {
            let mut owners = th.tail_owner().map(tail_pins).unwrap_or_default();
            for k in 0..i.c() {
                owners = crate::heap::pin_union(&owners, th.slot(base + i.b() + k));
            }
            let Some(o) = obj_of(th.slot(a)).filter(|o| o.is_managed()) else {
                return self.bad_program("invalid tail argument storage");
            };
            if o.method_table().ref_offsets().first() != Some(&0) {
                return self.bad_program("missing tail pin slot");
            }
            // SAFETY: the translator reserved a counted field at offset 0.
            unsafe { store(o.body(), Store::Ref, &owners) };
            return Ok(());
        }
        if i.opcode() == crate::extops::XFER {
            for k in 0..i.b() {
                self.transfer_pin(th.slot(a + k));
            }
            return Ok(());
        }
        match self.objs.transfer.len() {
            0 => th.set_slot(a, Value::Null),
            1 => {
                let g = self.objs.transfer.pop().expect("one pin");
                th.set_slot(a, Value::Obj(g));
            }
            _ => {
                let owners = self.objs.transfer.drain(..).fold(Value::Null, |acc, g| {
                    crate::heap::pin_union(&acc, &Value::Obj(g))
                });
                th.set_slot(a, owners);
            }
        }
        Ok(())
    }

    // ---- allocation ---------------------------------------------------------------------------

    /// A zeroed instance of class or box type `t`.
    pub fn new_object(&mut self, t: TypeId) -> R<Value> {
        let r = self.ts.ensure_layout(t);
        self.lift(r)?;
        if self.ts.ty(t).kind == TypeKind::Interface { return self.bad_program(format!("cannot create an instance of the interface {}", self.ts.ty(t).name)) }
        let ty = self.ts.ty(t);
        let object = alloc_object(&ty.mt);
        if let Some(method) = ty.obj.finalizer.get() {
            self.finalizers.register(&object, method);
        }
        Ok(Value::Obj(object))
    }

    fn require_closed_array(&mut self, arr_t: TypeId) -> R<()> {
        if self.ts.ty(arr_t).mt.flags & crate::types::method_table::flags::CONTAINS_GENERIC_VARIABLES != 0 {
            return Err(self.exc(RtExc::Other {
                type_name: "System.NotSupportedException".into(),
                message: "An array element type cannot contain generic parameters.".into(),
            }));
        }
        Ok(())
    }

    /// A zeroed single-dimensional array of type `arr_t` (an array type) with `len` elements.
    pub fn new_array(&mut self, arr_t: TypeId, len: i64) -> R<Value> {
        self.require_closed_array(arr_t)?;
        if !(0..=i32::MAX as i64).contains(&len) {
            return Err(self.exc(RtExc::Overflow));
        }
        if len > 0x7fff_ffc7 {
            return Err(self.exc(RtExc::OutOfMemory));
        }
        crate::heap::try_alloc_sz_array(&self.ts.ty(arr_t).mt, len as usize)
            .map(Value::Obj)
            .ok_or_else(|| self.exc(RtExc::OutOfMemory))
    }

    /// One counted write path for host-created SZ arrays of references.
    /// Keep the array alive even when producing an element calls managed code.
    pub(crate) fn new_ref_array_with<T>(
        &mut self, elem: &'static str, items: &[T], mut make: impl FnMut(&mut Self, &T) -> R<Value>,
    ) -> R<Value> {
        let t = self.ts.known_type(elem);
        let t = self.lift(t)?;
        let storage = self.ts.store_of_type(t);
        if self.lift(storage)? != Store::Ref {
            return self.bad_program("expected a reference array element");
        }
        let arr = self.new_array_of(t, items.len() as i64)?;
        let Some(o) = obj_of(&arr) else { return self.null_ref() };
        for (i, item) in items.iter().enumerate() {
            let v = make(self, item)?;
            // SAFETY: i is within this newly allocated array of references.
            unsafe { store_ref_elem(o, i, &v) };
        }
        Ok(arr)
    }

    pub(crate) fn new_ref_array(&mut self, elem: &'static str, items: &[Value]) -> R<Value> {
        self.new_ref_array_with(elem, items, |_, v| Ok(v.clone()))
    }

    /// An object[] holding the given values.
    pub fn new_object_array(&mut self, items: &[Value]) -> R<Value> {
        self.new_ref_array("System.Object", items)
    }

    /// A counted mutable reference slot for managed byref arguments.
    /// Keep the holder alive through the call and any output conversion.
    pub(crate) fn reference_slot(&mut self, initial: &Value) -> R<(Value, usize)> {
        let holder = self.new_object_array(std::slice::from_ref(initial))?;
        let address = obj_of(&holder).expect("a one-element object array").body() as usize;
        Ok((holder, address))
    }

    /// A string[] holding the given strings.
    pub fn new_string_array(&mut self, items: &[String]) -> R<Value> {
        self.new_ref_array_with("System.String", items, |rt, s| rt.new_string(s))
    }

    /// A zeroed array of element type elem (single-dimensional, created on demand).
    pub fn new_array_of(&mut self, elem: TypeId, len: i64) -> R<Value> {
        let r = self.ts.array_type(elem, 0);
        let t = self.lift(r)?;
        self.new_array(t, len)
    }

    pub fn new_md_array(&mut self, arr_t: TypeId, dims: &[i64], bounds: &[i32]) -> R<Value> {
        self.require_closed_array(arr_t)?;
        let td = self.ts.ty(arr_t);
        if !matches!(td.kind, TypeKind::Array { rank } if rank as usize == dims.len())
            || dims.is_empty() || dims.len() != bounds.len()
        {
            return self.bad_program("multi-dimensional array constructor rank mismatch");
        }
        if dims.len() == 1 && bounds[0] == 0 {
            let Some(elem) = td.element else { return self.bad_program("array without element type") };
            return self.new_array_of(elem, dims[0]);
        }
        let mut total = 1u32;
        for (&d, &lower) in dims.iter().zip(bounds) {
            if !(0..=i32::MAX as i64).contains(&d) {
                return Err(self.exc(RtExc::Overflow));
            }
            if d > 0 && i64::from(lower) + d - 1 > i64::from(i32::MAX) {
                return Err(self.exc(RtExc::Other {
                    type_name: "System.ArgumentOutOfRangeException".into(),
                    message: "The upper bound of a dimension exceeds Int32.MaxValue.".into(),
                }));
            }
            total = total.checked_mul(d as u32).ok_or_else(|| self.exc(RtExc::OutOfMemory))?;
        }
        if total > 0x7fff_ffc7 || dims.iter().any(|&d| d > 0x7fff_ffc7) {
            return Err(self.exc(RtExc::OutOfMemory));
        }
        let d32: Vec<u32> = dims.iter().map(|&d| d as u32).collect();
        crate::heap::try_alloc_md_array(&self.ts.ty(arr_t).mt, &d32, bounds)
            .map(Value::Obj)
            .ok_or_else(|| self.exc(RtExc::OutOfMemory))
    }

    fn string_table(&mut self) -> R<*const MethodTable> {
        if let Some(mt) = self.objs.string_mt {
            return Ok(mt);
        }
        let r = self.ts.known_type("System.String").and_then(|t| self.ts.ensure_layout(t).map(|_| t));
        let t = self.lift(r)?;
        let mt: *const MethodTable = &*self.ts.ty(t).mt;
        self.objs.string_mt = Some(mt);
        Ok(mt)
    }

    /// A new string with the given UTF-16 contents.
    pub fn new_string_u16(&mut self, chars: &[u16]) -> R<Value> {
        self.string_from_units(chars, None)
    }

    fn string_from_units(&mut self, chars: &[u16], _literal: Option<crate::metadata::AsmId>) -> R<Value> {
        // SAFETY: the string method table outlives every managed object.
        let mt = unsafe { &*self.string_table()? };
        let dynamic = || alloc_string(mt, chars.len());
        #[cfg(feature = "frozen-literals")]
        let g = _literal
            .filter(|&asm| !self.collectible_assembly(asm))
            .and_then(|_| self.objs.strings.frozen.try_alloc(mt, chars.len()))
            .unwrap_or_else(dynamic);
        #[cfg(not(feature = "frozen-literals"))]
        let g = dynamic();
        // SAFETY: the new string has room for `chars.len()` chars and the NUL after them.
        unsafe { std::ptr::copy_nonoverlapping(chars.as_ptr(), payload(&g).body() as *mut u16, chars.len()) };
        Ok(Value::Obj(g))
    }

    /// A new string of `len` zero chars (`string.FastAllocateString`).
    pub fn new_string_zeroed(&mut self, len: usize) -> R<Value> {
        let mt = self.string_table()?;
        // SAFETY: as above.
        Ok(Value::Obj(alloc_string(unsafe { &*mt }, len)))
    }

    pub fn new_string(&mut self, s: &str) -> R<Value> {
        let u: Vec<u16> = s.encode_utf16().collect();
        self.new_string_u16(&u)
    }

    // ---- type tests ---------------------------------------------------------------------------

    /// The type of an object value, `None` for null.
    pub fn type_of_value(&self, v: &Value) -> Option<TypeId> {
        obj_of(v).filter(|o| o.is_managed()).map(Obj::type_id)
    }

    pub fn is_instance(&mut self, v: &Value, t: TypeId) -> bool {
        match self.type_of_value(v) {
            Some(ot) => {
                let target = if self.ts.is_nullable(t) { self.ts.ty(t).generic_args[0] } else { t };
                self.ts.is_assignable(ot, target)
            }
            None => false,
        }
    }

    pub fn cast_failure(&mut self, v: &Value, to: TypeId) -> Value {
        let from = self.type_of_value(v).map(|t| self.ts.ty(t).name.to_string()).unwrap_or_default();
        let to = self.ts.ty(to).name.to_string();
        self.exc(RtExc::InvalidCast(format!("Unable to cast object of type '{from}' to type '{to}'.")))
    }

    pub(crate) fn op_castclass(&mut self, v: &Value, t: TypeId) -> R<()> {
        if v.is_null() || self.is_instance(v, t) {
            Ok(())
        } else {
            Err(self.cast_failure(v, t))
        }
    }

    // ---- arrays -------------------------------------------------------------------------------

    pub(crate) fn index_error(&mut self) -> Value {
        self.exc(RtExc::IndexOutOfRange)
    }

    /// Check an `stelem.ref` of `v` into array object `o`.
    pub(crate) fn check_array_store(&mut self, o: &Obj, v: &Value) -> R<()> {
        let Some(vt) = self.type_of_value(v) else { return Ok(()) };
        let mt = o.method_table();
        if mt.element_type.is_null() {
            return Ok(());
        }
        // SAFETY: an array's element type pointer is the leaked record of its element type.
        let et = TypeId(unsafe { (*(mt.element_type as *const MethodTable)).type_id });
        if vt == et || self.ts.is_assignable(vt, et) {
            Ok(())
        } else {
            Err(self.exc(RtExc::ArrayTypeMismatch))
        }
    }

    // ---- boxing -------------------------------------------------------------------------------

    /// A box of value type `t` holding the stack value `v` (primitives and enums; structs are the
    /// value-type support's).
    pub fn box_value(&mut self, t: TypeId, v: &Value) -> R<Value> {
        let st = self.prim_store(t)?;
        let b = self.new_object(t)?;
        if let (Some(o), Some(st)) = (obj_of(&b), st) {
            // SAFETY: the box has room for one value of the type.
            unsafe { store(o.body(), st, v) };
        }
        Ok(b)
    }

    fn prim_store(&mut self, t: TypeId) -> R<Option<Store>> {
        Ok(self.ts.prim_of_type(t).map(Store::of_prim))
    }

    /// The value in a box of primitive or enum type `t`.
    pub fn unbox_value(&mut self, v: &Value, t: TypeId) -> R<Value> {
        if v.is_null() {
            return self.null_ref();
        }
        let Some(ot) = self.type_of_value(v) else { return Err(self.cast_failure(v, t)) };
        let (a, b) = (self.ts.prim_of_type(ot), self.ts.prim_of_type(t));
        let compatible = ot == t || matches!((a, b), (Some(x), Some(y)) if Store::of_prim(x) == Store::of_prim(y) || (is_integral(x) && is_integral(y) && prim_size(x) == prim_size(y)));
        if !compatible {
            return Err(self.cast_failure(v, t));
        }
        let Some(st) = b.map(Store::of_prim) else { return self.bad_program("unbox of a value type needs the value-type support") };
        let o = obj_of(v).expect("a managed box");
        // SAFETY: a box of a primitive or enum holds one value of its storage kind.
        Ok(unsafe { load(o.body(), st) })
    }

    // ---- virtual lookup -----------------------------------------------------------------------

    /// Resolution failures occur when entering the selected body, including
    /// a reabstracted or ambiguous default on an otherwise valid interface.
    pub(crate) fn resolve_virtual_call(&mut self, ty: TypeId, decl: MethodId) -> R<(MethodId, bool)> {
        self.ts.checked_virtual(ty, decl).map_err(|failure| {
            self.exc(match failure.exception {
                Some(name) => RtExc::Other { type_name: name.into(), message: failure.message },
                None => RtExc::InvalidProgram(failure.message),
            })
        })
    }

    /// The function value that virtual method `decl` is on the object `this`, and whether `this`
    /// must be replaced by a pointer to the value in the box (a value-type target).
    pub fn virtual_func(&mut self, this: &Value, decl: MethodId) -> R<(Value, bool)> {
        let Some(o) = obj_of(this) else {
            return if this.is_null() { self.null_ref() } else { self.bad_program("virtual call on a non-object") };
        };
        if !o.is_managed() {
            return self.bad_program("virtual call on a function value");
        }
        let ot = o.type_id();
        let (target, unbox) = self.resolve_virtual_call(ot, decl)?;
        Ok((self.method_value(target), unbox))
    }

    // ---- the extension ops --------------------------------------------------------------------

    /// Run an object-model extension op (`160..=175`); `base` is the frame's register 0.
    pub(crate) fn ext_op(&mut self, th: &mut VmThread, i: Insn, base: usize) -> R<()> {
        use crate::extops::*;
        let (a, b, c) = (base + i.a(), base + i.b(), base + i.c());
        match i.opcode() {
            NEWOBJ => {
                let v = self.new_object(TypeId(i.aux))?;
                th.set_slot(a, v);
            }
            LDFLD => {
                let (off, st, from_ptr) = field_parts(i.aux);
                let v = match th.slot(b) {
                    Value::Obj(g) if !from_ptr => {
                        // SAFETY: `g` is live; the field is inside its body.
                        let o = unsafe { payload(g) };
                        unsafe { load(o.at(off), st) }
                    }
                    Value::Ptr(p) if from_ptr && *p != 0 => unsafe { load((*p + off) as *const u8, st) },
                    Value::NInt(p) | Value::I8(p) if from_ptr && *p != 0 => unsafe { load((*p as usize + off) as *const u8, st) },
                    Value::Null | Value::Ptr(0) => return self.null_ref(),
                    other => return self.bad_program(format!("ldfld on a {}", other.kind_name())),
                };
                th.set_slot(a, v);
            }
            STFLD => {
                let (off, st, from_ptr) = field_parts(i.aux);
                let v = th.slot(b).clone();
                match th.slot(a) {
                    Value::Obj(g) if !from_ptr => {
                        // SAFETY: as above.
                        let o = unsafe { payload(g) };
                        unsafe { store(o.at(off), st, &v) };
                    }
                    Value::Ptr(p) if from_ptr && *p != 0 => unsafe { store((*p + off) as *mut u8, st, &v) },
                    Value::NInt(p) | Value::I8(p) if from_ptr && *p != 0 => unsafe { store((*p as usize + off) as *mut u8, st, &v) },
                    Value::Null | Value::Ptr(0) => return self.null_ref(),
                    other => return self.bad_program(format!("stfld on a {}", other.kind_name())),
                }
            }
            LDVIRT => {
                let this = th.slot(b).clone();
                let (f, unbox) = self.virtual_func(&this, MethodId(i.aux))?;
                if unbox {
                    if let Some(o) = obj_of(&this) {
                        th.set_slot(b, Value::Ptr(o.body() as usize));
                    }
                }
                th.set_slot(a, f);
            }
            CASTCLASS => {
                let v = th.slot(b).clone();
                self.op_castclass(&v, TypeId(i.aux))?;
                th.set_slot(a, v);
            }
            ISINST => {
                let v = th.slot(b).clone();
                let r = if self.is_instance(&v, TypeId(i.aux)) { v } else { Value::Null };
                th.set_slot(a, r);
            }
            NEWARR => {
                let n = th.slot(b).as_integer().unwrap_or(0);
                let v = self.new_array(TypeId(i.aux), n)?;
                th.set_slot(a, v);
            }
            LDELEM => {
                let st = Store::from_u8(i.aux as u8);
                let idx = th.slot(c).as_integer().unwrap_or(-1);
                let arr = th.slot(b).clone();
                let Some(o) = obj_of(&arr).filter(|o| o.is_managed()) else { return self.null_ref() };
                if idx < 0 || idx as usize >= o.len() {
                    return Err(self.index_error());
                }
                if st == Store::Struct {
                    return self.bad_program("ldelem of a value type needs the value-type support");
                }
                // SAFETY: `idx` is in bounds and `st` is the element storage.
                let v = unsafe { load_elem(o, st, idx as usize) };
                th.set_slot(a, v);
            }
            STELEM => {
                let st = Store::from_u8(i.aux as u8);
                let idx = th.slot(b).as_integer().unwrap_or(-1);
                let arr = th.slot(a).clone();
                let v = th.slot(c).clone();
                let Some(o) = obj_of(&arr).filter(|o| o.is_managed()) else { return self.null_ref() };
                if idx < 0 || idx as usize >= o.len() {
                    return Err(self.index_error());
                }
                if st == Store::Struct {
                    return self.bad_program("stelem of a value type needs the value-type support");
                }
                if i.aux & ELEM_CHECKED != 0 {
                    self.check_array_store(o, &v)?;
                }
                // SAFETY: as above.
                unsafe { store(o.body().add(idx as usize * st.size()), st, &v) };
            }
            LDLEN => {
                let n = match obj_of(th.slot(b)).filter(|o| o.is_managed()) {
                    Some(o) => o.len(),
                    None => return self.null_ref(),
                };
                th.set_slot(a, Value::NInt(n as i64));
            }
            BOX => {
                let v = th.slot(b).clone();
                let r = self.box_value(TypeId(i.aux), &v)?;
                th.set_slot(a, r);
            }
            UNBOX => {
                let v = th.slot(b).clone();
                let r = self.unbox_value(&v, TypeId(i.aux))?;
                th.set_slot(a, r);
            }
            NULLCHK => {
                if th.slot(a).is_null() {
                    return self.null_ref();
                }
            }
            NEWMDARR => {
                let t = TypeId(i.aux);
                let rank = match self.ts.ty(t).kind {
                    TypeKind::Array { rank } => rank as usize,
                    _ => return self.bad_program("newobj of a multi-dimensional array on a non-array type"),
                };
                let mut dims = [0i64; 32];
                let mut bounds = [0i32; 32];
                let mut reg = b;
                for k in 0..rank {
                    if i.c() != 0 {
                        let Some(lb) = th.slot(reg).as_integer().and_then(|v| i32::try_from(v).ok()) else {
                            return self.bad_program("invalid array lower bound");
                        };
                        bounds[k] = lb;
                        reg += 1;
                    }
                    let Some(len) = th.slot(reg).as_integer() else { return self.bad_program("invalid array length") };
                    dims[k] = len;
                    reg += 1;
                }
                let v = self.new_md_array(t, &dims[..rank], &bounds[..rank])?;
                th.set_slot(a, v);
            }
            ARRAY_REF => {
                let arr = th.slot(a);
                let Some(o) = obj_of(arr).filter(|o| o.is_managed()) else { return self.null_ref() };
                let elem = o.method_table().element_type;
                // SAFETY: the array roots its type and thus the element method table.
                if elem.is_null() || unsafe { (*(elem as *const MethodTable)).type_id } != i.aux {
                    return Err(self.exc(RtExc::ArrayTypeMismatch));
                }
            }
            MDELEM => {
                let rank = (i.aux & 0xff) as usize;
                let st = Store::from_u8(((i.aux >> 8) & 0xff) as u8);
                let arr = th.slot(b).clone();
                let Some(o) = obj_of(&arr).filter(|o| o.is_managed()) else { return self.null_ref() };
                let mt = o.method_table();
                if rank == 0 || rank != usize::from(mt.rank.max(1)) || mt.element_type.is_null() {
                    return self.bad_program("array access rank mismatch");
                }
                let mut linear = 0usize;
                for k in 0..rank {
                    let Some(idx) = th.slot(c + k).as_integer() else { return self.bad_program("invalid array index") };
                    let Some((len, lb)) = crate::corelib::objects::md_dim(o, k) else { return self.bad_program("rank mismatch") };
                    let rel = idx.wrapping_sub(i64::from(lb)) as u64;
                    if rel >= u64::from(len) {
                        return Err(self.index_error());
                    }
                    linear = linear * len as usize + rel as usize;
                }
                // SAFETY: `linear` is within the array.
                let p = unsafe { o.body().add(linear * o.method_table().component_size()) };
                if i.aux & MD_ADDR != 0 {
                    th.set_slot(a, Value::Ptr(p as usize));
                } else if st == Store::Struct || st.size() != mt.component_size() {
                    return self.bad_program("array element layout mismatch");
                } else if i.aux & MD_SET != 0 {
                    let v = th.slot(a).clone();
                    if st == Store::Ref {
                        self.check_array_store(o, &v)?;
                    }
                    unsafe { store(p, st, &v) };
                } else {
                    let v = unsafe { load(p, st) };
                    th.set_slot(a, v);
                }
            }
            INITARR => {
                self.initialize_array(th.slot(a).clone(), |_| Ok(FieldId(i.aux)))?;
            }
            op => return Err(self.vm_error(lumen_vm::bytecode::VmError::BadOp(op))),
        }
        Ok(())
    }

    // ---- calling back into managed code -------------------------------------------------------

    /// Call a function value from a native.
    pub fn call_func(&mut self, f: Value, args: &[Value]) -> R<Value> {
        let th = self.th;
        // SAFETY: `th` is the thread the running native was called on; nothing else uses it
        // while the native runs.
        lumen_vm::bytecode::call1(self, unsafe { &mut *th }, f, args)
    }

    /// The method `name` (without parameters when `nparams == 0`) declared by the core library
    /// type `owner`.
    pub fn corelib_method(&mut self, owner: &'static str, name: &str, nparams: usize) -> R<MethodId> {
        let r = self.ts.known_type(owner);
        let t = self.lift(r)?;
        let found = self.ts.ty(t).methods.iter().copied().find(|&m| self.ts.method(m).name == name && self.ts.method(m).sig().params.len() == nparams);
        match found {
            Some(m) => Ok(m),
            None => self.bad_program(format!("{owner}::{name} is missing")),
        }
    }

    /// Call virtual method `decl` on `this` with `args` after the receiver.
    pub fn call_virtual(&mut self, this: &Value, decl: MethodId, args: &[Value]) -> R<Value> {
        let (f, unbox) = self.virtual_func(this, decl)?;
        let mut a = Vec::with_capacity(args.len() + 1);
        a.push(match (unbox, obj_of(this)) {
            (true, Some(o)) => Value::Ptr(o.body() as usize),
            _ => this.clone(),
        });
        a.extend_from_slice(args);
        self.call_func(f, &a)
    }

    /// `v.ToString()` as a Rust string (`"null"` is not special-cased; a null result is empty).
    pub fn to_string_of(&mut self, v: &Value) -> R<String> {
        if let Some(s) = text_of(v) {
            return Ok(s);
        }
        let m = self.corelib_method("System.Object", "ToString", 0)?;
        let r = self.call_virtual(v, m, &[])?;
        Ok(text_of(&r).unwrap_or_default())
    }

    /// A shallow copy of an object, array or string (`Object.MemberwiseClone`).
    pub fn clone_object(&mut self, v: &Value) -> R<Value> {
        use crate::types::method_table::Shape;
        let Some(o) = obj_of(v).filter(|o| o.is_managed()) else { return self.null_ref() };
        let mt = o.method_table();
        let g = match mt.shape {
            Shape::SzArray => alloc_sz_array(mt, o.len()),
            Shape::MdArray => {
                let rank = mt.rank as usize;
                // SAFETY: a multi-dimensional array stores `rank` lengths then `rank` lower bounds.
                let (dims, bounds): (Vec<u32>, Vec<i32>) = unsafe {
                    let h = (o.ref_addr() + 16) as *const u32;
                    ((0..rank).map(|i| *h.add(i)).collect(), (0..rank).map(|i| *(h.add(rank + i) as *const i32)).collect())
                };
                alloc_md_array(mt, &dims, &bounds)
            }
            Shape::String => alloc_string(mt, o.len()),
            _ => alloc_object(mt),
        };
        let n = o.body_size();
        // SAFETY: both bodies have `n` bytes; the new one is distinct.
        unsafe { std::ptr::copy_nonoverlapping(o.body(), payload(&g).body(), n) };
        // SAFETY: `g` is the only handle to the new object.
        unsafe { payload(&g).retain_refs() };
        if let Some(method) = self.ts.ty(o.type_id()).obj.finalizer.get() {
            self.finalizers.register(&g, method);
        }
        Ok(Value::Obj(g))
    }

    // ---- System.Type objects ------------------------------------------------------------------

    /// The `System.RuntimeType` object of `t` (one per type, so `==` is reference equality).
    pub fn type_object(&mut self, t: TypeId) -> R<Value> {
        if let Some(v) = self.objs.type_objs.get(&t) {
            return Ok(v.clone());
        }
        let r = self.ts.known_type("System.RuntimeType");
        let rt = self.lift(r)?;
        let obj = self.new_object(rt)?;
        let mt: *const MethodTable = &*self.ts.ty(t).mt;
        if let Some(o) = obj_of(&obj) {
            if let Some(&f) = self.ts.ty(rt).fields.iter().find(|&&f| &*self.ts.field(f).name == "m_handle") {
                let off = self.ts.field(f).offset as usize;
                // SAFETY: `m_handle` is a pointer-sized field of the new object.
                unsafe { o.at(8 + off).cast::<usize>().write_unaligned(mt as usize) };
            }
            self.objs.type_of_obj.insert(o.ref_addr(), t);
        }
        self.objs.type_objs.insert(t, obj.clone());
        Ok(obj)
    }

    /// The type a `System.Type` object stands for.
    pub fn type_of_type_object(&self, v: &Value) -> Option<TypeId> {
        obj_of(v).and_then(|o| self.objs.type_of_obj.get(&o.ref_addr()).copied())
    }
}

fn is_integral(p: Prim) -> bool {
    !matches!(p, Prim::R4 | Prim::R8 | Prim::Bool | Prim::Char)
}

fn prim_size(p: Prim) -> usize {
    Store::of_prim(p).size()
}
