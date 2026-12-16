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

use std::collections::HashMap;

use lumen_vm::bytecode::{Insn, Lang};
use lumen_vm::heap::Gc;

use crate::heap::{alloc_md_array, alloc_object, alloc_string, alloc_sz_array, payload, ref_word, value_of_word, Obj};
use crate::runtime::{RtExc, Runtime, VmThread};
use crate::types::{MethodId, MethodTable, Prim, Store, TypeId, TypeKind};
use crate::value::Value;

type R<T> = Result<T, Value>;

/// Object-model state of a runtime.
#[derive(Default)]
pub struct ObjRt {
    string_mt: Option<*const MethodTable>,
    pub(crate) interned: HashMap<Vec<u16>, Value>,
    type_objs: HashMap<TypeId, Value>,
    type_of_obj: HashMap<usize, TypeId>,
    /// Objects a returning method keeps alive for its caller (see [`Runtime::pin_op`]).
    transfer: Vec<Gc<Obj>>,
    /// The one RuntimeModule every type reports (reflection over modules is not supported).
    pub(crate) module_obj: Option<Value>,
    /// The RuntimeMethodInfo of each method (by MethodId), so reflection returns one object per method.
    pub(crate) method_infos: HashMap<u32, Value>,
    /// The RtFieldInfo of each field (by FieldId), and the field each of those objects stands for (by object identity).
    pub(crate) field_infos: HashMap<u32, Value>,
    pub(crate) field_info_ids: HashMap<usize, crate::types::FieldId>,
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
        Store::R4 => p.cast::<f32>().write_unaligned(v.as_float().unwrap_or(0.0) as f32),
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

    pub(crate) fn has_pending_pins(&self) -> bool {
        !self.objs.transfer.is_empty()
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
        if i.opcode() == crate::extops::XFER {
            for k in 0..i.b() {
                self.transfer_pin(th.slot(a + k));
            }
            return Ok(());
        }
        match self.objs.transfer.len() {
            0 => {}
            1 => {
                let g = self.objs.transfer.pop().expect("one pin");
                th.set_slot(a, Value::Obj(g));
            }
            _ => {
                let items: Vec<Value> = self.objs.transfer.drain(..).map(Value::Obj).collect();
                let arr = self.new_object_array(&items)?;
                th.set_slot(a, arr);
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

    /// A zeroed single-dimensional array of type `arr_t` (an array type) with `len` elements.
    pub fn new_array(&mut self, arr_t: TypeId, len: i64) -> R<Value> {
        if !(0..=i32::MAX as i64).contains(&len) {
            return Err(self.exc(RtExc::Overflow));
        }
        Ok(Value::Obj(alloc_sz_array(&self.ts.ty(arr_t).mt, len as usize)))
    }

    /// A zeroed array of element type `elem` (single-dimensional, created on demand).
    /// An `object[]` holding `items`.
    pub fn new_object_array(&mut self, items: &[Value]) -> R<Value> {
        let object = self.ts.known_type("System.Object");
        let object = self.lift(object)?;
        let arr = self.new_array_of(object, items.len() as i64)?;
        if let Some(o) = obj_of(&arr) {
            for (i, v) in items.iter().enumerate() {
                // SAFETY: `i < len` and the elements are references.
                unsafe { store(o.body().add(i * 8), Store::Ref, v) };
            }
        }
        Ok(arr)
    }

    /// A `string[]` holding `items`.
    pub fn new_string_array(&mut self, items: &[String]) -> R<Value> {
        let string = self.ts.known_type("System.String");
        let string = self.lift(string)?;
        let arr = self.new_array_of(string, items.len() as i64)?;
        for (i, s) in items.iter().enumerate() {
            let v = self.new_string(s)?;
            if let Some(o) = obj_of(&arr) {
                // SAFETY: `i < len` and the elements are references.
                unsafe { store(o.body().add(i * 8), Store::Ref, &v) };
            }
        }
        Ok(arr)
    }

    pub fn new_array_of(&mut self, elem: TypeId, len: i64) -> R<Value> {
        let r = self.ts.array_type(elem, 0);
        let t = self.lift(r)?;
        self.new_array(t, len)
    }

    pub fn new_md_array(&mut self, arr_t: TypeId, dims: &[i64], bounds: &[i32]) -> R<Value> {
        let mut total: i64 = 1;
        for &d in dims {
            if !(0..=i32::MAX as i64).contains(&d) {
                return Err(self.exc(RtExc::Overflow));
            }
            total = total.saturating_mul(d);
        }
        if total > i32::MAX as i64 {
            return Err(self.exc(RtExc::OutOfMemory));
        }
        let d32: Vec<u32> = dims.iter().map(|&d| d as u32).collect();
        Ok(Value::Obj(alloc_md_array(&self.ts.ty(arr_t).mt, &d32, bounds)))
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
        let mt = self.string_table()?;
        // SAFETY: `mt` is the leaked record of `System.String`.
        let g = alloc_string(unsafe { &*mt }, chars.len());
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

    /// The interned string with these chars (what `ldstr` and `string.Intern` give).
    pub fn intern_u16(&mut self, chars: &[u16]) -> R<Value> {
        if let Some(v) = self.objs.interned.get(chars) {
            return Ok(v.clone());
        }
        let v = self.new_string_u16(chars)?;
        self.objs.interned.insert(chars.to_vec(), v.clone());
        Ok(v)
    }

    pub fn intern(&mut self, s: &str) -> R<Value> {
        let u: Vec<u16> = s.encode_utf16().collect();
        self.intern_u16(&u)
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
        let r = self.ts.resolve_virtual(ot, decl);
        let (target, unbox) = self.lift(r)?;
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
                let dims: Vec<i64> = (0..rank).map(|k| th.slot(b + k).as_integer().unwrap_or(0)).collect();
                let v = self.new_md_array(t, &dims, &vec![0; rank])?;
                th.set_slot(a, v);
            }
            MDELEM => {
                let rank = (i.aux & 0xff) as usize;
                let st = Store::from_u8(((i.aux >> 8) & 0xff) as u8);
                let arr = th.slot(b).clone();
                let Some(o) = obj_of(&arr).filter(|o| o.is_managed()) else { return self.null_ref() };
                let mut linear = 0usize;
                for k in 0..rank {
                    let idx = th.slot(c + k).as_integer().unwrap_or(-1);
                    let Some((len, lb)) = crate::corelib::objects::md_dim(o, k) else { return self.bad_program("rank mismatch") };
                    let rel = idx - lb as i64;
                    if rel < 0 || rel >= len as i64 {
                        return Err(self.index_error());
                    }
                    linear = linear * len as usize + rel as usize;
                }
                // SAFETY: `linear` is within the array.
                let p = unsafe { o.body().add(linear * o.method_table().component_size()) };
                if i.aux & MD_ADDR != 0 {
                    th.set_slot(a, Value::Ptr(p as usize));
                } else if st == Store::Struct {
                    return self.bad_program("a value-type element is accessed through its address");
                } else if i.aux & MD_SET != 0 {
                    let v = th.slot(a).clone();
                    unsafe { store(p, st, &v) };
                } else {
                    let v = unsafe { load(p, st) };
                    th.set_slot(a, v);
                }
            }
            INITARR => {
                let arr = th.slot(a).clone();
                let Some(o) = obj_of(&arr).filter(|o| o.is_managed()) else { return self.null_ref() };
                let r = self.init_array_from_field(o, crate::types::FieldId(i.aux));
                self.lift(r)?;
            }
            op => return Err(self.vm_error(lumen_vm::bytecode::VmError::BadOp(op))),
        }
        Ok(())
    }

    /// `RuntimeHelpers.InitializeArray`: copy the data of an RVA static field into an array.
    fn init_array_from_field(&mut self, o: &Obj, f: crate::types::FieldId) -> Result<(), String> {
        let (asm, rid, ty) = {
            let fd = self.ts.field(f);
            (fd.asm, fd.rid, fd.ty.clone())
        };
        let n = o.len() * o.method_table().component_size();
        let declared = match &ty {
            crate::metadata::SigType::ValueType(tok) => {
                let t = self.ts.type_of_token(asm, *tok)?;
                let def = self.ts.ty(t).def.ok_or("array data type has no definition")?;
                self.ts.universe.get(def.asm).class_layout(def.rid).map_or(n, |(_, s)| s as usize)
            }
            _ => n,
        };
        let n = n.min(declared);
        let a = self.ts.universe.get(asm).clone();
        let data = a.field_data(rid, n).ok_or("the array data field has no initial data")?;
        // SAFETY: the array body has at least `n` bytes and holds no references (a primitive array).
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), o.body(), n) };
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
