//! Value types and pointers at run time (P1-2).
//!
//! A struct is its bytes at the CoreCLR field offsets (`types::layout`), wherever it lives: inside
//! an object, an array element, a box or the storage of a frame. A struct value on the evaluation
//! stack is a `Ptr` to those bytes, and every store of it copies them ([`copy_value`]), counting the
//! references inside. A managed pointer is the raw address, so `ldflda`, `ldelema`, `ldloca` and
//! the unmanaged pointers of `unsafe` code are the same thing.
//!
//! A frame's struct locals, address-taken locals and temporaries are one zeroed block, the
//! *frame block*, taken from a per-runtime stack of chunks when the method starts (`FRAME`) and
//! given back when it returns (`FRAME_END`), so vector math on small structs allocates nothing.
//! Bodies that are suspended and resumed out of order (async) keep their block in an object
//! instead (`FRAME_HEAP`).
//!
//! A struct returned from a method travels through the return buffer: `RETV` copies it there
//! (counting its references), `TAKE` moves it into the caller's temporary.

use lumen_vm::bytecode::{Insn, Lang};

use crate::extops::{self, FRAME_HEAP};
use crate::heap::{alloc_object, payload, release_word, retain_word, ObjData};
use crate::objects::{field_parts, load, obj_of, store};
use crate::runtime::{RtExc, Runtime, VmThread};
use crate::types::{FieldId, Store, TypeId};
use crate::value::Value;

type R<T> = Result<T, Value>;

const CHUNK: usize = 1 << 18;
const MAX_CHUNKS: usize = 256;
const FRAME_HEADER: usize = 16;

/// Run-time state of the value-type support.
#[derive(Default)]
pub struct State {
    chunks: Vec<Box<[u128]>>,
    cur: usize,
    off: usize,
    retbuf: Vec<u64>,
}

fn zeroed_chunk(bytes: usize) -> Box<[u128]> {
    vec![0u128; bytes.div_ceil(16)].into_boxed_slice()
}

impl State {
    /// `size` zeroed bytes after a `header` of bytes; the address of the first body byte.
    fn alloc(&mut self, size: usize, header: usize) -> Option<usize> {
        let need = header + size;
        if self.chunks.is_empty() {
            self.chunks.push(zeroed_chunk(CHUNK));
        }
        let (saved_cur, saved_off) = (self.cur, self.off);
        let mut start = (self.off + 15) & !15;
        if start + need > self.chunks[self.cur].len() * 16 {
            if self.cur + 1 >= MAX_CHUNKS {
                return None;
            }
            self.cur += 1;
            start = 0;
            match self.chunks.get(self.cur) {
                Some(c) if c.len() * 16 >= need => {}
                Some(_) => self.chunks[self.cur] = zeroed_chunk(need.max(CHUNK)),
                None => self.chunks.push(zeroed_chunk(need.max(CHUNK))),
            }
        }
        let base = self.chunks[self.cur].as_ptr() as usize + start;
        self.off = start + need;
        let (end_cur, end_off) = (self.cur, self.off);
        // SAFETY: the chunk holds `start + need` bytes and is not moved while a frame uses it.
        unsafe {
            std::ptr::write_bytes((base + header) as *mut u8, 0, size);
            if header >= 8 {
                (base as *mut u32).write(saved_cur as u32);
                ((base + 4) as *mut u32).write(saved_off as u32);
                ((base + 8) as *mut u32).write(end_cur as u32);
                ((base + 12) as *mut u32).write(end_off as u32);
            }
        }
        Some(base + header)
    }

    /// Give back everything allocated after the frame block whose body is at `body`.
    ///
    /// # Safety
    /// `body` came from `alloc` with a frame header.
    unsafe fn trim(&mut self, body: usize) {
        let base = body - FRAME_HEADER;
        self.cur = ((base + 8) as *const u32).read() as usize;
        self.off = ((base + 12) as *const u32).read() as usize;
    }

    /// Give back the frame block whose body is at `body`, and everything allocated after it.
    ///
    /// # Safety
    /// `body` came from `alloc` with a frame header.
    unsafe fn release(&mut self, body: usize) {
        let base = body - FRAME_HEADER;
        self.cur = (base as *const u32).read() as usize;
        self.off = ((base + 4) as *const u32).read() as usize;
    }
}

// ---- copying ------------------------------------------------------------------------------------

/// Copy `size` bytes of a struct from `src` to `dst`; the references at `refs` (offsets from the
/// start of the struct) of the new contents are counted and those of the old contents released.
///
/// # Safety
/// Both addresses hold a struct of that size and reference layout.
pub unsafe fn copy_value(dst: usize, src: usize, size: usize, refs: &[u32]) {
    if refs.is_empty() {
        crate::corelib::mem::copy(dst, src, size);
        return;
    }
    let mut small = [0usize; 8];
    let mut big;
    let olds: &mut [usize] = if refs.len() <= small.len() {
        &mut small[..refs.len()]
    } else {
        big = vec![0usize; refs.len()];
        &mut big
    };
    for (k, &o) in refs.iter().enumerate() {
        olds[k] = crate::corelib::mem::read::<usize>(dst + o as usize);
    }
    crate::corelib::mem::copy(dst, src, size);
    for (k, &o) in refs.iter().enumerate() {
        let new = crate::corelib::mem::read::<usize>(dst + o as usize);
        if new != 0 {
            retain_word(new);
        }
        if olds[k] != 0 {
            release_word(olds[k]);
        }
    }
}

/// Zero a struct, releasing its references.
///
/// # Safety
/// `dst` holds a struct of that size and reference layout.
pub unsafe fn zero_value(dst: usize, size: usize, refs: &[u32]) {
    for &o in refs {
        let w = crate::corelib::mem::read::<usize>(dst + o as usize);
        if w != 0 {
            crate::corelib::mem::write::<usize>(dst + o as usize, 0);
            release_word(w);
        }
    }
    crate::corelib::mem::fill(dst, 0, size);
}

fn address(v: &Value) -> Option<usize> {
    match v {
        Value::Ptr(p) => Some(*p),
        Value::NInt(n) | Value::I8(n) => Some(*n as usize),
        _ => None,
    }
}

impl Runtime {
    fn target(&mut self, v: &Value) -> R<usize> {
        match address(v) {
            Some(p) if p != 0 => Ok(p),
            Some(_) => Err(self.exc(RtExc::NullReference)),
            None if v.is_null() => Err(self.exc(RtExc::NullReference)),
            None => self.bad_program(format!("a {} is not a pointer", v.kind_name())),
        }
    }

    /// Whether static field  holds an object reference (its address cell then keeps a counted
    /// reference word).
    pub(crate) fn is_ref_static(&mut self, f: FieldId) -> bool {
        let (asm, ty) = {
            let fd = self.ts.field(f);
            (fd.asm, fd.ty.clone())
        };
        match self.ts.type_of_sig_in(asm, &ty, &crate::generics::GenericArgs::default()) {
            Ok(t) => !self.ts.is_value_type(t) && !matches!(self.ts.ty(t).kind, crate::types::TypeKind::Pointer | crate::types::TypeKind::ByRef),
            Err(_) => false,
        }
    }

    pub(crate) fn cell_word_addr(cell: &Value) -> Option<usize> {
        let Value::Cell(g) = cell else { return None };
        // SAFETY: cells are only borrowed mutably by the setters.
        match unsafe { payload(g) }.data() {
            ObjData::Cell(v) => Some(v as *const Value as usize + 8),
            _ => None,
        }
    }

    fn struct_facts(&self, t: TypeId) -> (usize, Vec<u32>) {
        let td = self.ts.ty(t);
        (td.obj.size.get() as usize, td.mt.ref_offsets().to_vec())
    }

    pub(crate) fn exec_value_op(&mut self, th: &mut VmThread, i: Insn, base: usize) -> R<()> {
        let (a, b, c) = (base + i.a(), base + i.b(), base + i.c());
        match i.opcode() {
            extops::FRAME => {
                let t = TypeId(i.aux & !FRAME_HEAP & !extops::FRAME_TRIM);
                let (size, _) = self.struct_facts(t);
                let anchor = if i.aux & FRAME_HEAP != 0 {
                    Value::Obj(alloc_object(&self.ts.ty(t).mt))
                } else {
                    match self.vt.alloc(size, FRAME_HEADER) {
                        Some(p) => Value::Ptr(p),
                        None => return Err(self.exc(RtExc::StackOverflow)),
                    }
                };
                th.set_slot(a, anchor);
            }
            extops::FRAME_END => {
                if let Value::Ptr(body) = *th.slot(a) {
                    if i.aux & extops::FRAME_TRIM != 0 {
                        // SAFETY: the block of this frame is still allocated.
                        unsafe { self.vt.trim(body) };
                        return Ok(());
                    }
                    let (size, refs) = self.struct_facts(TypeId(i.aux & !FRAME_HEAP & !extops::FRAME_TRIM));
                    // SAFETY: the block of this frame is still allocated; its references are released once.
                    unsafe {
                        for &o in &refs {
                            let w = crate::corelib::mem::read::<usize>(body + o as usize);
                            if w != 0 {
                                crate::corelib::mem::write::<usize>(body + o as usize, 0);
                                release_word(w);
                            }
                        }
                        let _ = size;
                        self.vt.release(body);
                    }
                }
            }
            extops::LEA => {
                let p = match th.slot(b) {
                    Value::Ptr(p) => *p,
                    // SAFETY: the anchor object is alive in its register.
                    Value::Obj(g) => unsafe { payload(g) }.body() as usize,
                    _ => return self.bad_program("a frame block anchor is missing"),
                };
                th.set_slot(a, Value::Ptr(p + i.aux as usize));
            }
            extops::COPY if i.aux == extops::BLOCK => {
                let n = th.slot(c).as_integer().unwrap_or(0) as usize;
                let (dst, src) = (self.target(&th.slot(a).clone())?, self.target(&th.slot(b).clone())?);
                // SAFETY: the program asks for `n` valid bytes at both addresses.
                unsafe { crate::corelib::mem::copy(dst, src, n) };
            }
            extops::ZERO if i.aux == extops::BLOCK => {
                let n = th.slot(c).as_integer().unwrap_or(0) as usize;
                let byte = th.slot(b).as_integer().unwrap_or(0) as u8;
                let dst = self.target(&th.slot(a).clone())?;
                // SAFETY: as above.
                unsafe { crate::corelib::mem::fill(dst, byte, n) };
            }
            extops::COPY => {
                let (dst, src) = (self.target(&th.slot(a).clone())?, self.target(&th.slot(b).clone())?);
                let (size, refs) = self.struct_facts(TypeId(i.aux));
                // SAFETY: both pointers address structs of the type.
                unsafe { copy_value(dst, src, size, &refs) };
            }
            extops::ZERO => {
                let dst = self.target(&th.slot(a).clone())?;
                let (size, refs) = self.struct_facts(TypeId(i.aux));
                // SAFETY: the pointer addresses a struct of the type.
                unsafe { zero_value(dst, size, &refs) };
            }
            extops::LDIND => {
                let p = self.target(&th.slot(b).clone())?;
                let st = Store::from_u8(i.aux as u8);
                // SAFETY: the pointer addresses a value of the storage kind.
                let old = unsafe { load(p as *const u8, st) };
                let operand = th.slot(c).clone();
                let result = if i.aux & extops::ATOMIC_XCHG != 0 {
                    unsafe { store(p as *mut u8, st, &operand) };
                    old
                } else if i.aux & extops::ATOMIC_ADD != 0 {
                    let new = match crate::arith::binary(crate::extops::AOp::Add, &old, &operand) {
                        Ok(v) => v,
                        Err(e) => return Err(self.arith_err(e)),
                    };
                    let new = match st {
                        Store::I4 => Value::i4(new.as_integer().unwrap_or(0) as i32),
                        _ => new,
                    };
                    unsafe { store(p as *mut u8, st, &new) };
                    new
                } else if i.aux & extops::ATOMIC_CAS != 0 {
                    let comparand = th.slot(c + 1).clone();
                    let same = match (old.as_integer(), comparand.as_integer()) {
                        (Some(x), Some(y)) => x == y,
                        _ => old.identity() == comparand.identity(),
                    };
                    if same {
                        unsafe { store(p as *mut u8, st, &operand) };
                    }
                    old
                } else {
                    old
                };
                th.set_slot(a, result);
            }
            extops::STIND => {
                let p = self.target(&th.slot(a).clone())?;
                let v = th.slot(b).clone();
                // SAFETY: as above.
                unsafe { store(p as *mut u8, Store::from_u8(i.aux as u8), &v) };
            }
            extops::ADDR => {
                let (off, _, from_ptr) = field_parts(i.aux);
                let v = th.slot(b).clone();
                let p = match &v {
                    Value::Obj(g) if !from_ptr => {
                        // SAFETY: the field is inside the live object's body.
                        let o = unsafe { payload(g) };
                        if !o.is_managed() {
                            return self.bad_program("the address of a field of a function value");
                        }
                        o.at(off) as usize
                    }
                    other => self.target(other)? + off,
                };
                th.set_slot(a, Value::Ptr(p));
            }
            extops::LDELEMA => {
                let idx = th.slot(c).as_integer().unwrap_or(-1);
                let arr = th.slot(b).clone();
                let Some(o) = obj_of(&arr).filter(|o| o.is_managed()) else { return self.null_ref() };
                if idx < 0 || idx as usize >= o.len() {
                    return Err(self.index_error());
                }
                let p = o.body() as usize + idx as usize * o.method_table().component_size();
                th.set_slot(a, Value::Ptr(p));
            }
            extops::BOXV => {
                let src = self.target(&th.slot(b).clone())?;
                let t = TypeId(i.aux);
                let (size, refs) = self.struct_facts(t);
                let g = alloc_object(&self.ts.ty(t).mt);
                // SAFETY: the box has room for the struct; `src` holds one.
                unsafe { copy_value(payload(&g).body() as usize, src, size, &refs) };
                th.set_slot(a, Value::Obj(g));
            }
            extops::UNBOXV => {
                let v = th.slot(b).clone();
                if v.is_null() {
                    return self.null_ref();
                }
                let t = TypeId(i.aux);
                if self.type_of_value(&v) != Some(t) {
                    return Err(self.cast_failure(&v, t));
                }
                let o = obj_of(&v).expect("a managed box");
                th.set_slot(a, Value::Ptr(o.body() as usize));
            }
            extops::RETV => {
                let src = self.target(&th.slot(b).clone())?;
                let (size, refs) = self.struct_facts(TypeId(i.aux));
                let words = size.div_ceil(8).max(1);
                if self.vt.retbuf.len() < words {
                    self.vt.retbuf.resize(words, 0);
                }
                let dst = self.vt.retbuf.as_mut_ptr() as usize;
                // SAFETY: the buffer holds `size` bytes; its old contents are borrowed, so only
                // the new references are counted.
                unsafe {
                    crate::corelib::mem::copy(dst, src, size);
                    for &o in &refs {
                        let w = crate::corelib::mem::read::<usize>(dst + o as usize);
                        if w != 0 {
                            retain_word(w);
                        }
                    }
                }
                th.set_slot(a, Value::Ptr(dst));
            }
            extops::TAKE => {
                let (dst, src) = (self.target(&th.slot(a).clone())?, self.target(&th.slot(b).clone())?);
                let (size, refs) = self.struct_facts(TypeId(i.aux));
                // SAFETY: `src` holds a struct whose references the buffer owns; they move to `dst`.
                unsafe {
                    for &o in &refs {
                        let w = crate::corelib::mem::read::<usize>(dst + o as usize);
                        if w != 0 {
                            release_word(w);
                        }
                    }
                    crate::corelib::mem::copy(dst, src, size);
                }
            }
            extops::LDSFLDA => {
                let f = FieldId(i.aux);
                let (owner, slot, asm, ty) = {
                    let fd = self.ts.field(f);
                    (fd.owner, fd.slot as usize, fd.asm, fd.ty.clone())
                };
                self.ensure_class_init(th, owner)?;
                let existing = self.ts.statics_of(owner).borrow()[slot].clone();
                if let Value::Cell(g) = &existing {
                    // SAFETY: a static's cell stays in the statics table.
                    let p = match unsafe { payload(g) }.data() {
                        ObjData::Cell(v) => v as *const Value as usize + 8,
                        _ => return self.bad_program("a static cell is not a cell"),
                    };
                    th.set_slot(a, Value::Ptr(p));
                    return Ok(());
                }
                let is_struct = match self.ts.type_of_sig_in(asm, &ty, &crate::generics::GenericArgs::default()) {
                    Ok(t) => self.ts.is_value_type(t) && self.ts.prim_of_type(t).is_none(),
                    Err(_) => false,
                };
                if !is_struct {
                    let scalar = matches!(existing, Value::I4(_) | Value::I8(_) | Value::R4(_) | Value::R8(_) | Value::NInt(_) | Value::Ptr(_));
                    let reference = !scalar && self.is_ref_static(f);
                    if !scalar && !reference {
                        return self.bad_program("the address of a static field that is not a number");
                    }
                    let cell = Value::Cell(crate::heap::alloc(crate::heap::NO_TYPE, ObjData::Cell(if reference { Value::NInt(0) } else { existing.clone() })));
                    if reference {
                        let Value::Cell(g) = &cell else { unreachable!() };
                        // SAFETY: the cell payload is an 8-byte word that holds the counted reference.
                        unsafe {
                            if let ObjData::Cell(v) = payload(g).data() {
                                store((v as *const Value as usize + 8) as *mut u8, Store::Ref, &existing);
                            }
                        }
                    }
                    self.ts.statics_of(owner).borrow_mut()[slot] = cell.clone();
                    let Value::Cell(g) = &cell else { unreachable!() };
                    // SAFETY: the cell was just stored in the statics table.
                    let p = match unsafe { payload(g) }.data() {
                        ObjData::Cell(v) => v as *const Value as usize + 8,
                        _ => unreachable!(),
                    };
                    th.set_slot(a, Value::Ptr(p));
                    return Ok(());
                }
                let holder = match existing {
                    Value::Obj(_) => existing,
                    _ => {
                        let t = self.ts.type_of_sig_in(asm, &ty, &crate::generics::GenericArgs::default());
                        let t = self.lift(t)?;
                        let r = self.ts.ensure_layout(t);
                        self.lift(r)?;
                        let g = Value::Obj(alloc_object(&self.ts.ty(t).mt));
                        self.ts.statics_of(owner).borrow_mut()[slot] = g.clone();
                        g
                    }
                };
                let o = obj_of(&holder).expect("a static holder");
                th.set_slot(a, Value::Ptr(o.body() as usize));
            }
            extops::LOCALLOC => {
                let n = th.slot(b).as_integer().unwrap_or(0);
                if !(0..=i32::MAX as i64).contains(&n) {
                    return Err(self.exc(RtExc::Overflow));
                }
                match self.vt.alloc(n as usize, 0) {
                    Some(p) => th.set_slot(a, Value::NInt(p as i64)),
                    None => return Err(self.exc(RtExc::StackOverflow)),
                }
            }
            extops::FNPTR => {
                let v = th.slot(b).as_integer().unwrap_or(0);
                let Some(p) = crate::delegates::FnPtr::decode(v) else { return self.null_ref() };
                let f = crate::delegates::func_of(self, p)?;
                th.set_slot(a, f);
            }
            op => return Err(self.vm_error(lumen_vm::bytecode::VmError::BadOp(op))),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_nest_and_release() {
        let mut s = State::default();
        let a = s.alloc(40, FRAME_HEADER).unwrap();
        let b = s.alloc(24, FRAME_HEADER).unwrap();
        assert!(b > a);
        let l = s.alloc(100, 0).unwrap();
        assert!(l > b);
        // SAFETY: `b` and `a` came from `alloc` with frame headers, released innermost first.
        unsafe {
            s.release(b);
            let b2 = s.alloc(24, FRAME_HEADER).unwrap();
            assert_eq!(b2, b);
            s.release(a);
        }
        assert_eq!(s.alloc(40, FRAME_HEADER).unwrap(), a);
    }

    #[test]
    fn large_blocks_get_their_own_chunk() {
        let mut s = State::default();
        let big = s.alloc(CHUNK * 2, FRAME_HEADER).unwrap();
        // SAFETY: the block is `CHUNK * 2` zeroed bytes.
        unsafe { assert_eq!(*((big + CHUNK * 2 - 1) as *const u8), 0) };
        unsafe { s.release(big) };
        assert_eq!(s.cur, 0);
    }
}
