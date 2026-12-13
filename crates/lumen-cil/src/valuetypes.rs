//! Value types and pointers at run time (P1-2).
//!
//! # Structs
//!
//! A struct value is a heap object of the struct's type holding one value slot per instance field
//! (`ObjData::Fields`; a nested struct is a nested object). The evaluation stack treats struct
//! values as immutable shared handles: every *store* into storage (`stloc`, `starg`, `stfld`,
//! `stsfld`, `stelem`, `stobj`, `box`) copies, and a callee copies an argument it can modify
//! (`ldarga` / `starg`) when it starts. A struct that is stored somewhere therefore owns its
//! object, which is what makes a pointer to it (the object itself, see below) stable.
//!
//! # Pointers
//!
//! - `Ref { idx, obj }`: a managed pointer to value slot `idx` of `obj`: a field, an array
//!   element, a cell (an address-taken reference local), a static. The pointer keeps `obj` alive.
//! - `Obj(g)`: a managed pointer to the struct object `g` itself (`ldloca` of a struct local).
//!   Every struct operation also accepts a `Ref` whose slot holds the struct, which is how a
//!   pointer to a struct element of an array or a struct field is represented.
//! - `NInt(addr)`: an unmanaged address into unmanaged memory (`ObjData::Raw` blocks owned by an
//!   anchor register: `stackalloc`, address-taken blittable locals, pinned data).
//!
//! Reading or writing a scalar through a `Ref` goes through the slot's little-endian image, so
//! reinterpreting stores (`Unsafe.As<float, int>`, a byte written into an `int` slot) behave as
//! they do in CoreCLR.

use std::ptr;

use lumen_vm::heap::Gc;

use lumen_vm::bytecode::Insn;

use crate::extops::{self, ind};
use crate::heap::{alloc, payload, Obj, ObjData, NO_TYPE};
use crate::layout::Loc;
use crate::metadata::AsmId;
use crate::metadata::SigType;
use crate::runtime::{RtExc, Runtime, VmThread};
use crate::types::{FieldId, TypeId, TypeKind, TypeSystem};
use crate::value::{Value, W};

#[derive(Debug)]
pub enum PtrError {
    Null,
    Invalid(&'static str),
}

pub type PResult<T> = Result<T, PtrError>;

#[inline(always)]
fn obj_mut(g: &Gc<Obj>) -> &mut Obj {
    // SAFETY: the heap is single threaded and no reference into the payload outlives one call.
    unsafe { &mut *(**g).as_ptr() }
}

/// Whether `g` is a struct value (or a boxed struct).
#[inline]
pub fn is_struct(g: &Gc<Obj>) -> bool {
    // SAFETY: only the kind of the payload is read.
    matches!(unsafe { payload(g) }.data, ObjData::Struct(_))
}

/// The address of slot `idx` of `g`, when the object stores value slots.
pub fn slot_ptr(g: &Gc<Obj>, idx: usize) -> Option<*mut Value> {
    match &mut obj_mut(g).data {
        ObjData::Struct(f) | ObjData::Fields(f) => f.get_mut(idx).map(|p| p as *mut Value),
        ObjData::Cell(v) => (idx == 0).then_some(v as *mut Value),
        // SAFETY: `idx` is in range and the borrowed storage outlives every object.
        ObjData::Slots(p, n) => (idx < *n).then(|| unsafe { p.add(idx) }),
        _ => None,
    }
}

// ---- struct values ---------------------------------------------------------------------------

pub fn new_struct(t: TypeId, slots: Vec<Value>) -> Value {
    Value::Obj(alloc(t, ObjData::Struct(slots.into_boxed_slice())))
}

impl TypeSystem {
    /// The instance fields of `t` in slot order, with the assembly their types belong to.
    pub fn instance_fields(&self, t: TypeId) -> Vec<(AsmId, SigType)> {
        let mut v: Vec<_> = self.ty(t).fields.iter().map(|&f| self.field(f)).filter(|f| !f.is_static()).collect();
        v.sort_by_key(|f| f.slot);
        v.into_iter().map(|f| (f.asm, f.ty.clone())).collect()
    }

    /// A zeroed instance of struct `t`.
    pub fn zero_struct(&mut self, t: TypeId) -> Value {
        let slots = self.instance_fields(t).into_iter().map(|(a, ty)| self.default_value(a, &ty)).collect();
        new_struct(t, slots)
    }

    /// The struct type a `ValueType` signature token names (`None` for enums and primitives).
    pub fn struct_of(&mut self, asm: AsmId, tok: cildec::Token) -> Option<TypeId> {
        let d = self.universe.resolve_type(asm, tok)?;
        let t = self.type_from_def(d).ok()?;
        (self.ty(t).kind == TypeKind::Struct && self.primitive_of_name(t).is_none()).then_some(t)
    }

    /// The primitive a `ValueType` token such as `System.Int32` stands for.
    pub fn value_primitive(&mut self, asm: AsmId, tok: cildec::Token) -> Option<SigType> {
        let d = self.universe.resolve_type(asm, tok)?;
        let t = self.type_from_def(d).ok()?;
        self.primitive_of_name(t)
    }

    /// The primitive a CoreLib struct such as `System.Int32` stands for.
    pub fn primitive_of_name(&self, t: TypeId) -> Option<SigType> {
        Some(match &*self.ty(t).name {
            "System.Boolean" => SigType::Bool,
            "System.Char" => SigType::Char,
            "System.SByte" => SigType::I1,
            "System.Byte" => SigType::U1,
            "System.Int16" => SigType::I2,
            "System.UInt16" => SigType::U2,
            "System.Int32" => SigType::I4,
            "System.UInt32" => SigType::U4,
            "System.Int64" => SigType::I8,
            "System.UInt64" => SigType::U8,
            "System.Single" => SigType::R4,
            "System.Double" => SigType::R8,
            "System.IntPtr" => SigType::IntPtr,
            "System.UIntPtr" => SigType::UIntPtr,
            _ => return None,
        })
    }
}

/// A value that can be stored without sharing: a struct is cloned, anything else is returned.
pub fn own(v: &Value) -> Value {
    match v {
        Value::Obj(g) if is_struct(g) => Value::Obj(clone_struct(g)),
        _ => v.clone(),
    }
}

pub fn clone_struct(g: &Gc<Obj>) -> Gc<Obj> {
    let o = obj_mut(g);
    let data = match &o.data {
        ObjData::Struct(f) => ObjData::Struct(f.iter().map(own).collect()),
        _ => ObjData::Struct(Box::new([])),
    };
    alloc(o.ty, data)
}

/// `*dst = *src` for two structs of one type, keeping the identity of `dst` and of the structs
/// nested in it.
pub fn copy_into(dst: &Gc<Obj>, src: &Gc<Obj>) {
    if Gc::ptr_eq(dst, src) {
        return;
    }
    let (ObjData::Struct(d), ObjData::Struct(s)) =(&mut obj_mut(dst).data, &obj_mut(src).data) else { return };
    for (d, s) in d.iter_mut().zip(s.iter()) {
        assign(d, s);
    }
}

/// Store `v` into a slot with value semantics: a struct is copied into the struct already there.
pub fn assign(slot: &mut Value, v: &Value) {
    match (&*slot, v) {
        (Value::Obj(d), Value::Obj(s)) if is_struct(d) && is_struct(s) => copy_into(&d.clone(), s),
        _ => *slot = own(v),
    }
}

fn zero_like(v: &Value) -> Value {
    match v {
        Value::I4(_) => Value::i4(0),
        Value::I8(_) => Value::I8(0),
        Value::R4(_) => Value::r4(0.0),
        Value::R8(_) => Value::R8(0.0),
        Value::NInt(_) => Value::NInt(0),
        Value::Ptr(_) => Value::Ptr(0),
        _ => Value::Null,
    }
}

pub fn zero_in_place(g: &Gc<Obj>) {
    if let ObjData::Struct(f) = &mut obj_mut(g).data {
        for s in f.iter_mut() {
            match s {
                Value::Obj(n) if is_struct(n) => zero_in_place(&n.clone()),
                s => *s = zero_like(s),
            }
        }
    }
}

// ---- the little-endian image of a scalar slot ------------------------------------------------

fn image(v: &Value) -> Option<([u8; 8], usize)> {
    Some(match v {
        Value::I4(W(x)) => (widen(x.to_le_bytes()), 4),
        Value::R4(W(x)) => (widen(x.to_bits().to_le_bytes()), 4),
        Value::I8(x) | Value::NInt(x) => (x.to_le_bytes(), 8),
        Value::R8(x) => (x.to_bits().to_le_bytes(), 8),
        Value::Ptr(p) => ((*p as u64).to_le_bytes(), 8),
        _ => return None,
    })
}

fn widen(b: [u8; 4]) -> [u8; 8] {
    [b[0], b[1], b[2], b[3], 0, 0, 0, 0]
}

fn from_image(template: &Value, b: [u8; 8]) -> Value {
    let lo = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let all = u64::from_le_bytes(b);
    match template {
        Value::I4(_) => Value::i4(lo as i32),
        Value::R4(_) => Value::r4(f32::from_bits(lo)),
        Value::I8(_) => Value::I8(all as i64),
        Value::NInt(_) => Value::NInt(all as i64),
        Value::R8(_) => Value::R8(f64::from_bits(all)),
        Value::Ptr(_) => Value::Ptr(all as usize),
        _ => Value::Null,
    }
}

/// Bytes of the memory operand of an [`ind`] kind.
pub fn ind_size(kind: u32) -> usize {
    match kind {
        ind::I1 | ind::U1 => 1,
        ind::I2 | ind::U2 => 2,
        ind::I4 | ind::U4 | ind::R4 => 4,
        _ => 8,
    }
}

fn decode(kind: u32, b: [u8; 8]) -> Value {
    match kind {
        ind::I1 => Value::i4(b[0] as i8 as i32),
        ind::U1 => Value::i4(b[0] as i32),
        ind::I2 => Value::i4(i16::from_le_bytes([b[0], b[1]]) as i32),
        ind::U2 => Value::i4(u16::from_le_bytes([b[0], b[1]]) as i32),
        ind::I4 | ind::U4 => Value::i4(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        ind::R4 => Value::r4(f32::from_bits(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
        ind::R8 => Value::R8(f64::from_bits(u64::from_le_bytes(b))),
        ind::I => Value::NInt(i64::from_le_bytes(b)),
        _ => Value::I8(i64::from_le_bytes(b)),
    }
}

fn encode(kind: u32, v: &Value) -> PResult<[u8; 8]> {
    let bad = PtrError::Invalid("a store of an operand of the wrong type");
    Ok(match kind {
        ind::R4 => widen(((v.as_float().ok_or(bad)?) as f32).to_bits().to_le_bytes()),
        ind::R8 => v.as_float().ok_or(bad)?.to_bits().to_le_bytes(),
        _ => match v {
            Value::Ptr(p) => (*p as u64).to_le_bytes(),
            _ => v.as_integer().ok_or(bad)?.to_le_bytes(),
        },
    })
}

fn read_slot(kind: u32, slot: &Value) -> PResult<Value> {
    if kind == ind::REF {
        return match slot {
            Value::Null | Value::Str(_) | Value::Obj(_) | Value::Func(_) | Value::Ref { .. } => Ok(slot.clone()),
            _ => Err(PtrError::Invalid("a reference read from a scalar location")),
        };
    }
    let (img, w) = image(slot).ok_or(PtrError::Invalid("a scalar read from a reference location"))?;
    if ind_size(kind) > w {
        return Err(PtrError::Invalid("a read wider than its location"));
    }
    Ok(decode(kind, img))
}

fn write_slot(kind: u32, slot: &mut Value, v: &Value) -> PResult<()> {
    if kind == ind::REF {
        *slot = v.clone();
        return Ok(());
    }
    let bytes = encode(kind, v)?;
    let n = ind_size(kind);
    match image(slot) {
        Some((mut img, w)) => {
            if n > w {
                return Err(PtrError::Invalid("a write wider than its location"));
            }
            img[..n].copy_from_slice(&bytes[..n]);
            *slot = from_image(slot, img);
        }
        None => *slot = decode(kind, bytes),
    }
    Ok(())
}

// ---- unmanaged memory ------------------------------------------------------------------------

/// A zeroed unmanaged block of `bytes` bytes and its address.
pub fn alloc_raw(bytes: usize) -> (Value, usize) {
    let words = bytes.div_ceil(8).max(1);
    let block: Box<[u64]> = vec![0u64; words].into_boxed_slice();
    let addr = block.as_ptr() as usize;
    (Value::Obj(alloc(NO_TYPE, ObjData::Raw(block))), addr)
}

/// The address of the block an anchor owns.
pub fn raw_addr(anchor: &Value) -> Option<usize> {
    match anchor {
        Value::Obj(g) => match &obj_mut(g).data {
            ObjData::Raw(b) => Some(b.as_ptr() as usize),
            _ => None,
        },
        _ => None,
    }
}

/// The unmanaged address of a managed pointer (`conv.u` of a `ref`): possible only for memory that
/// is unmanaged already.
pub fn pin_address(v: &Value) -> Option<usize> {
    match v {
        Value::NInt(a) => Some(*a as usize),
        Value::Ptr(a) => Some(*a),
        Value::Ref { idx, obj } => match &obj_mut(obj).data {
            ObjData::Raw(b) => Some(b.as_ptr() as usize + *idx as usize),
            _ => None,
        },
        _ => None,
    }
}

/// # Safety
/// `addr` is readable for the size of `kind`.
unsafe fn raw_read(kind: u32, addr: usize) -> Value {
    let mut b = [0u8; 8];
    ptr::copy_nonoverlapping(addr as *const u8, b.as_mut_ptr(), ind_size(kind));
    decode(kind, b)
}

/// # Safety
/// `addr` is writable for the size of `kind`.
unsafe fn raw_write(kind: u32, addr: usize, v: &Value) -> PResult<()> {
    let b = encode(kind, v)?;
    ptr::copy_nonoverlapping(b.as_ptr(), addr as *mut u8, ind_size(kind));
    Ok(())
}

// ---- places ----------------------------------------------------------------------------------

/// What a pointer designates.
pub enum Place {
    Slot(*mut Value),
    Struct(Gc<Obj>),
    Raw(usize),
}

pub fn place(v: &Value) -> PResult<Place> {
    match v {
        Value::Ref { idx, obj } => slot_ptr(obj, *idx as usize).map(Place::Slot).ok_or(PtrError::Invalid("a pointer into an object without value slots")),
        Value::Obj(g) => Ok(Place::Struct(g.clone())),
        Value::NInt(a) if *a != 0 => Ok(Place::Raw(*a as usize)),
        Value::Ptr(a) if *a != 0 => Ok(Place::Raw(*a)),
        Value::Null | Value::NInt(_) | Value::Ptr(_) => Err(PtrError::Null),
        _ => Err(PtrError::Invalid("not a pointer")),
    }
}

pub fn ldind(kind: u32, p: &Value) -> PResult<Value> {
    match place(p)? {
        // SAFETY: the pointer designates a live slot or the caller's own unmanaged memory.
        Place::Slot(s) => read_slot(kind, unsafe { &*s }),
        Place::Struct(g) => match slot_ptr(&g, 0) {
            Some(s) => read_slot(kind, unsafe { &*s }),
            None => Err(PtrError::Invalid("a scalar read through a pointer to a struct")),
        },
        Place::Raw(a) => {
            if kind == ind::REF {
                return Err(PtrError::Invalid("an object reference cannot live in unmanaged memory"));
            }
            Ok(unsafe { raw_read(kind, a) })
        }
    }
}

pub fn stind(kind: u32, p: &Value, v: &Value) -> PResult<()> {
    match place(p)? {
        Place::Slot(s) => write_slot(kind, unsafe { &mut *s }, v),
        Place::Struct(g) => match slot_ptr(&g, 0) {
            Some(s) => write_slot(kind, unsafe { &mut *s }, v),
            None => Err(PtrError::Invalid("a scalar write through a pointer to a struct")),
        },
        Place::Raw(a) => {
            if kind == ind::REF {
                return Err(PtrError::Invalid("an object reference cannot live in unmanaged memory"));
            }
            unsafe { raw_write(kind, a, v) }
        }
    }
}

// ---- structs through pointers ----------------------------------------------------------------

fn read_loc(ts: &mut TypeSystem, loc: Loc, addr: usize) -> PResult<Value> {
    match loc {
        Loc::Scalar(k) => Ok(unsafe { raw_read(k, addr) }),
        Loc::Struct(t) => read_struct(ts, t, addr),
        Loc::Ref => Err(PtrError::Invalid("a reference field in unmanaged memory")),
    }
}

/// A struct of type `t` read from unmanaged memory (`t` must be blittable).
pub fn read_struct(ts: &mut TypeSystem, t: TypeId, addr: usize) -> PResult<Value> {
    let l = ts.layout_of(t).map_err(|_| PtrError::Invalid("a struct without a layout"))?;
    if !l.blittable {
        return Err(PtrError::Invalid("a struct with references in unmanaged memory"));
    }
    let mut slots = Vec::with_capacity(l.fields.len());
    for f in &l.fields {
        slots.push(read_loc(ts, f.loc, addr + f.offset as usize)?);
    }
    Ok(new_struct(t, slots))
}

fn write_loc(ts: &mut TypeSystem, loc: Loc, addr: usize, v: &Value) -> PResult<()> {
    match loc {
        Loc::Scalar(k) => unsafe { raw_write(k, addr, v) },
        Loc::Struct(t) => write_struct(ts, t, addr, v),
        Loc::Ref => Err(PtrError::Invalid("a reference field in unmanaged memory")),
    }
}

pub fn write_struct(ts: &mut TypeSystem, t: TypeId, addr: usize, v: &Value) -> PResult<()> {
    let l = ts.layout_of(t).map_err(|_| PtrError::Invalid("a struct without a layout"))?;
    let Value::Obj(g) = v else { return Err(PtrError::Invalid("a struct operand is not a struct")) };
    let ObjData::Struct(slots) = &obj_mut(g).data else { return Err(PtrError::Invalid("a struct operand is not a struct")) };
    for (f, s) in l.fields.iter().zip(slots.iter()) {
        write_loc(ts, f.loc, addr + f.offset as usize, s)?;
    }
    Ok(())
}

pub fn ldobj(ts: &mut TypeSystem, p: &Value, t: TypeId) -> PResult<Value> {
    match place(p)? {
        Place::Struct(g) => Ok(Value::Obj(clone_struct(&g))),
        Place::Slot(s) => Ok(own(unsafe { &*s })),
        Place::Raw(a) => read_struct(ts, t, a),
    }
}

pub fn stobj(ts: &mut TypeSystem, p: &Value, v: &Value, t: TypeId) -> PResult<()> {
    match place(p)? {
        Place::Struct(g) => match v {
            Value::Obj(s) => {
                copy_into(&g, s);
                Ok(())
            }
            _ => Err(PtrError::Invalid("a struct operand is not a struct")),
        },
        Place::Slot(s) => {
            assign(unsafe { &mut *s }, v);
            Ok(())
        }
        Place::Raw(a) => write_struct(ts, t, a, v),
    }
}

pub fn initobj(ts: &mut TypeSystem, p: &Value, t: Option<TypeId>) -> PResult<()> {
    match place(p)? {
        Place::Struct(g) => zero_in_place(&g),
        Place::Slot(s) => {
            let s = unsafe { &mut *s };
            match s {
                Value::Obj(g) if is_struct(g) => zero_in_place(&g.clone()),
                s => *s = zero_like(s),
            }
        }
        Place::Raw(a) => {
            let t = t.ok_or(PtrError::Invalid("initobj of unmanaged memory needs a type"))?;
            let size = ts.layout_of(t).map_err(|_| PtrError::Invalid("a struct without a layout"))?.size;
            unsafe { ptr::write_bytes(a as *mut u8, 0, size as usize) };
        }
    }
    Ok(())
}

// ---- fields through pointers -----------------------------------------------------------------

struct FieldInfo {
    owner: TypeId,
    slot: usize,
}

fn field_info(ts: &TypeSystem, f: FieldId) -> FieldInfo {
    let fd = ts.field(f);
    FieldInfo { owner: fd.owner, slot: fd.slot as usize }
}

fn raw_field(ts: &mut TypeSystem, fi: &FieldInfo) -> PResult<crate::layout::FieldLoc> {
    let l = ts.layout_of(fi.owner).map_err(|_| PtrError::Invalid("a struct without a layout"))?;
    l.fields.get(fi.slot).copied().ok_or(PtrError::Invalid("field outside its layout"))
}

fn raw_base(v: &Value) -> Option<PResult<usize>> {
    let a = match v {
        Value::NInt(a) => *a as usize,
        Value::Ptr(a) => *a,
        _ => return None,
    };
    Some(if a == 0 { Err(PtrError::Null) } else { Ok(a) })
}

/// The object whose slots a field access through `base` addresses.
fn holder_of(base: &Value) -> PResult<Gc<Obj>> {
    match base {
        Value::Obj(g) => Ok(g.clone()),
        Value::Ref { idx, obj } => match slot_ptr(obj, *idx as usize) {
            // SAFETY: slot pointers come from live objects.
            Some(s) => match unsafe { &*s } {
                Value::Obj(g) => Ok(g.clone()),
                _ => Ok(obj.clone()),
            },
            None => Err(PtrError::Invalid("a field of an object without value slots")),
        },
        Value::Null => Err(PtrError::Null),
        _ => Err(PtrError::Invalid("a field of a value that is not an object")),
    }
}

pub fn ldflda(ts: &mut TypeSystem, base: &Value, f: FieldId) -> PResult<Value> {
    let fi = field_info(ts, f);
    if let Some(a) = raw_base(base) {
        let loc = raw_field(ts, &fi)?;
        return Ok(Value::NInt((a? + loc.offset as usize) as i64));
    }
    Ok(Value::Ref { idx: fi.slot as u32, obj: holder_of(base)? })
}

pub fn ldfld(ts: &mut TypeSystem, base: &Value, f: FieldId) -> PResult<Value> {
    let fi = field_info(ts, f);
    if let Some(a) = raw_base(base) {
        let loc = raw_field(ts, &fi)?;
        return read_loc(ts, loc.loc, a? + loc.offset as usize);
    }
    let g = holder_of(base)?;
    match slot_ptr(&g, fi.slot) {
        // SAFETY: the slot belongs to the live object `g`.
        Some(s) => Ok(unsafe { (*s).clone() }),
        None => Err(PtrError::Invalid("a field of an object without value slots")),
    }
}

pub fn stfld(ts: &mut TypeSystem, base: &Value, f: FieldId, v: &Value, value_semantics: bool) -> PResult<()> {
    let fi = field_info(ts, f);
    if let Some(a) = raw_base(base) {
        let loc = raw_field(ts, &fi)?;
        return write_loc(ts, loc.loc, a? + loc.offset as usize, v);
    }
    let g = holder_of(base)?;
    match slot_ptr(&g, fi.slot) {
        Some(s) => {
            // SAFETY: the slot belongs to the live object `g`.
            let s = unsafe { &mut *s };
            if value_semantics {
                assign(s, v);
            } else {
                *s = v.clone();
            }
            Ok(())
        }
        None => Err(PtrError::Invalid("a field of an object without value slots")),
    }
}
// ---- pointer arithmetic ----------------------------------------------------------------------

/// `p + n` elements of `size` bytes.
pub fn ptr_add(p: &Value, n: i64, size: usize) -> PResult<Value> {
    match p {
        Value::Ref { idx, obj } => {
            let i = (*idx as i64).checked_add(n).filter(|i| (0..=u32::MAX as i64).contains(i)).ok_or(PtrError::Invalid("pointer arithmetic left its object"))?;
            Ok(Value::Ref { idx: i as u32, obj: obj.clone() })
        }
        Value::NInt(a) => Ok(Value::NInt(a.wrapping_add(n.wrapping_mul(size as i64)))),
        Value::Ptr(a) => Ok(Value::NInt((*a as i64).wrapping_add(n.wrapping_mul(size as i64)))),
        Value::Obj(_) => {
            if n == 0 {
                Ok(p.clone())
            } else {
                Err(PtrError::Invalid("pointer arithmetic on a pointer to a local"))
            }
        }
        Value::Null if n == 0 => Ok(Value::Null),
        _ => Err(PtrError::Invalid("pointer arithmetic on a value that is not a pointer")),
    }
}

pub fn ptr_add_bytes(p: &Value, n: i64, elem: usize) -> PResult<Value> {
    match p {
        Value::Ref { .. } => {
            if elem == 0 || n % elem as i64 != 0 {
                return Err(PtrError::Invalid("a byte offset that is not a whole number of elements"));
            }
            ptr_add(p, n / elem as i64, elem)
        }
        _ => ptr_add(p, n, 1),
    }
}

/// `target - origin` in bytes.
pub fn byte_offset(origin: &Value, target: &Value, elem: usize) -> PResult<i64> {
    match (origin, target) {
        (Value::Ref { idx: a, obj: x }, Value::Ref { idx: b, obj: y }) if Gc::ptr_eq(x, y) => Ok((*b as i64 - *a as i64) * elem as i64),
        _ => match (pin_address(origin), pin_address(target)) {
            (Some(a), Some(b)) => Ok(b as i64 - a as i64),
            _ => Err(PtrError::Invalid("the offset between pointers into different objects")),
        },
    }
}

pub fn are_same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Ref { idx: i, obj: x }, Value::Ref { idx: j, obj: y }) => i == j && Gc::ptr_eq(x, y),
        (Value::Obj(x), Value::Obj(y)) => Gc::ptr_eq(x, y),
        (Value::Obj(x), Value::Ref { idx, obj }) | (Value::Ref { idx, obj }, Value::Obj(x)) => match slot_ptr(obj, *idx as usize) {
            Some(s) => matches!(unsafe { &*s }, Value::Obj(y) if Gc::ptr_eq(x, y)),
            None => false,
        },
        _ => match (a.as_integer(), b.as_integer()) {
            (Some(x), Some(y)) => x == y,
            _ => matches!((a, b), (Value::Null, Value::Null)),
        },
    }
}

pub fn is_null(v: &Value) -> bool {
    matches!(v, Value::Null | Value::NInt(0) | Value::Ptr(0))
}

// ---- the extension ops -----------------------------------------------------------------------

impl Runtime {
    fn ptr_exc(&mut self, e: PtrError) -> Value {
        match e {
            PtrError::Null => self.exc(RtExc::NullReference),
            PtrError::Invalid(m) => self.exc(RtExc::InvalidProgram(m.into())),
        }
    }

    fn static_holder(&mut self, owner: TypeId) -> Gc<Obj> {
        if let Some(g) = self.ts.static_holders.borrow().get(&owner) {
            return g.clone();
        }
        let (p, n) = {
            let mut st = self.ts.ty(owner).statics.borrow_mut();
            (st.as_mut_ptr(), st.len())
        };
        let g = alloc(NO_TYPE, ObjData::Slots(p, n));
        self.ts.static_holders.borrow_mut().insert(owner, g.clone());
        g
    }

    /// Run one of the value-type and pointer extension ops (176..=191); `base` is the frame base.
    pub(crate) fn exec_value_op(&mut self, th: &mut VmThread, i: &Insn, base: usize) -> Result<(), Value> {
        let (a, b, c) = (base + i.a(), base + i.b(), base + i.c());
        let aux = i.aux;
        match i.opcode() {
            extops::LDIND => {
                let v = ldind(aux, th.slot(b)).map_err(|e| self.ptr_exc(e))?;
                th.set_slot(a, v);
            }
            extops::STIND => {
                stind(aux, th.slot(a), th.slot(b)).map_err(|e| self.ptr_exc(e))?;
            }
            extops::LDOBJ => {
                let v = ldobj(&mut self.ts, th.slot(b), TypeId(aux)).map_err(|e| self.ptr_exc(e))?;
                th.set_slot(a, v);
            }
            extops::STOBJ => {
                stobj(&mut self.ts, th.slot(a), th.slot(b), TypeId(aux)).map_err(|e| self.ptr_exc(e))?;
            }
            extops::CPOBJ => {
                let t = TypeId(aux);
                let v = ldobj(&mut self.ts, th.slot(b), t).map_err(|e| self.ptr_exc(e))?;
                stobj(&mut self.ts, th.slot(a), &v, t).map_err(|e| self.ptr_exc(e))?;
            }
            extops::INITOBJ => {
                let t = (aux != u32::MAX).then_some(TypeId(aux));
                initobj(&mut self.ts, th.slot(a), t).map_err(|e| self.ptr_exc(e))?;
            }
            extops::ZERO => {
                let v = self.ts.zero_struct(TypeId(aux));
                th.set_slot(a, v);
            }
            extops::COPYVAL => {
                let v = own(th.slot(b));
                th.set_slot(a, v);
            }
            extops::COPYINTO => {
                if let (Value::Obj(d), Value::Obj(s)) = (th.slot(a), th.slot(b)) {
                    copy_into(d, s);
                } else {
                    return Err(self.exc(RtExc::InvalidProgram("a struct copy between values that are not structs".into())));
                }
            }
            extops::LDFLDA => {
                let v = ldflda(&mut self.ts, th.slot(b), FieldId(aux)).map_err(|e| self.ptr_exc(e))?;
                th.set_slot(a, v);
            }
            extops::LDFLDV => {
                let v = ldfld(&mut self.ts, th.slot(b), FieldId(aux)).map_err(|e| self.ptr_exc(e))?;
                th.set_slot(a, v);
            }
            extops::STFLDV => {
                let value_semantics = i.c() != 0;
                stfld(&mut self.ts, th.slot(a), FieldId(aux), th.slot(b), value_semantics).map_err(|e| self.ptr_exc(e))?;
            }
            extops::RAW => match aux & 0xff {
                extops::raw::NEW => {
                    let (anchor, _) = alloc_raw((aux >> 8) as usize);
                    th.set_slot(a, anchor);
                }
                extops::raw::ADDR => {
                    let addr = raw_addr(th.slot(b)).ok_or_else(|| self.exc(RtExc::InvalidProgram("the address of a block that is not unmanaged memory".into())))?;
                    th.set_slot(a, Value::NInt(addr as i64));
                }
                _ => {
                    let size = th.slot(b).as_integer().filter(|&n| (0..=(1 << 31)).contains(&n)).ok_or_else(|| self.exc(RtExc::Overflow))?;
                    let (anchor, addr) = alloc_raw(size as usize);
                    th.set_slot(c, anchor);
                    th.set_slot(a, Value::NInt(addr as i64));
                }
            },
            extops::PTROP => {
                let size = (aux >> 8) as usize;
                match aux & 0xff {
                    extops::ptr::CELL => match th.slot(b) {
                        Value::Cell(g) => {
                            let v = Value::Ref { idx: 0, obj: g.clone() };
                            th.set_slot(a, v);
                        }
                        _ => return Err(self.exc(RtExc::InvalidProgram("the address of a local that is not in a cell".into()))),
                    },
                    extops::ptr::ADD | extops::ptr::ADD_BYTES => {
                        let n = th.slot(c).as_integer().ok_or_else(|| self.exc(RtExc::InvalidProgram("a pointer offset that is not an integer".into())))?;
                        let r = if aux & 0xff == extops::ptr::ADD { ptr_add(th.slot(b), n, size) } else { ptr_add_bytes(th.slot(b), n, size) };
                        let v = r.map_err(|e| self.ptr_exc(e))?;
                        th.set_slot(a, v);
                    }
                    extops::ptr::BYTE_OFFSET => {
                        let n = byte_offset(th.slot(b), th.slot(c), size).map_err(|e| self.ptr_exc(e))?;
                        th.set_slot(a, Value::NInt(n));
                    }
                    extops::ptr::IS_NULL => {
                        let r = is_null(th.slot(b));
                        th.set_slot(a, Value::bool(r));
                    }
                    _ => {
                        let r = are_same(th.slot(b), th.slot(c));
                        th.set_slot(a, Value::bool(r));
                    }
                }
            }
            extops::LDSFLDA => {
                let (owner, slot) = {
                    let fd = self.ts.field(FieldId(aux));
                    (fd.owner, fd.slot)
                };
                self.ensure_class_init(th, owner)?;
                let obj = self.static_holder(owner);
                th.set_slot(a, Value::Ref { idx: slot, obj });
            }
            op => return Err(self.exc(RtExc::InvalidProgram(format!("extension opcode {op} is not implemented")))),
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_images_overlay() {
        let mut slot = Value::i4(0x1122_3344);
        write_slot(ind::U1, &mut slot, &Value::i4(0xAB)).unwrap();
        assert_eq!(slot.as_i4(), Some(0x1122_33AB));
        assert_eq!(read_slot(ind::I1, &slot).unwrap().as_i4(), Some(0xABu8 as i8 as i32));
        assert_eq!(read_slot(ind::U2, &slot).unwrap().as_i4(), Some(0x33AB));
    }

    #[test]
    fn float_int_reinterpretation() {
        let mut slot = Value::r4(1.0);
        assert_eq!(read_slot(ind::I4, &slot).unwrap().as_i4(), Some(0x3f80_0000));
        write_slot(ind::I4, &mut slot, &Value::i4(0x4000_0000)).unwrap();
        assert!(matches!(slot, Value::R4(W(f)) if f == 2.0));
        assert!(read_slot(ind::I8, &slot).is_err());
    }

    #[test]
    fn raw_blocks_read_and_write() {
        let (anchor, addr) = alloc_raw(16);
        assert_eq!(raw_addr(&anchor), Some(addr));
        let p = Value::NInt(addr as i64);
        stind(ind::I4, &p, &Value::i4(-5)).unwrap();
        let p4 = ptr_add(&p, 1, 4).unwrap();
        stind(ind::U1, &p4, &Value::i4(0x1ff)).unwrap();
        assert_eq!(ldind(ind::I4, &p).unwrap().as_i4(), Some(-5));
        assert_eq!(ldind(ind::I4, &p4).unwrap().as_i4(), Some(0xff));
        assert_eq!(ldind(ind::I8, &p).unwrap().as_integer(), Some((0xffi64 << 32) | 0xffff_fffb));
        assert!(matches!(ldind(ind::I4, &Value::NInt(0)), Err(PtrError::Null)));
    }
}
