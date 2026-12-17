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

use lumen_vm::bytecode::{Insn, Lang, Storage};

use crate::extops::{self, FRAME_HEAP};
use crate::heap::{alloc_object, payload, release_word, retain_word, ObjData, StaticSlot};
use crate::metadata::SigType;
use crate::objects::{field_parts, load, obj_of, store};
use crate::runtime::{RtExc, Runtime, VmThread};
use crate::types::{FieldId, Store, TypeId};
use crate::value::Value;

type R<T> = Result<T, Value>;

const CHUNK: usize = 1 << 18;
const MAX_CHUNKS: usize = 256;
const FRAME_HEADER: usize = 32;

/// Run-time state of the value-type support.
///
/// Every VM thread (a managed thread, a coroutine) has its own stack of frame blocks, so threads
/// that interleave and end out of order never see each other's blocks. A stack that empties gives
/// its chunks back to a small pool.
#[derive(Default)]
pub struct State {
    stacks: Vec<Stack>,
    pool: Vec<Box<[u128]>>,
    /// The struct a call returns, until the caller takes it.
    pub(crate) retbuf: Vec<u64>,
}

struct Stack {
    key: usize,
    chunks: Vec<Box<[u128]>>,
    cur: usize,
    off: usize,
    top: usize,
}

fn zeroed_chunk(bytes: usize) -> Box<[u128]> {
    vec![0u128; bytes.div_ceil(16)].into_boxed_slice()
}

const POOLED_CHUNKS: usize = 4;

/// Header of a frame block, before its body: the stack position before the block (`cur`, `off`),
/// the end of its live storage (including localloc), the body below it and its type.
mod header {
    pub const SAVED_CUR: usize = 32;
    pub const SAVED_OFF: usize = 28;
    pub const END_CUR: usize = 24;
    pub const END_OFF: usize = 20;
    pub const PREV: usize = 16;
    pub const TYPE: usize = 8;
}

impl State {
    /// Shared by RETV, LLVM aggregate calls and CoreLib native returns.
    /// The caller consumes the previous result before entering another call.
    #[inline]
    pub(crate) fn result_buffer(&mut self, bytes: usize) -> usize {
        let words = bytes.div_ceil(8).max(1);
        if self.retbuf.len() < words {
            self.retbuf.resize(words, 0);
        }
        self.retbuf.as_mut_ptr() as usize
    }

    /// Initialize reference slots before the first counted store.
    pub(crate) fn zeroed_result(&mut self, bytes: usize) -> usize {
        let dst = self.result_buffer(bytes);
        self.retbuf[..bytes.div_ceil(8).max(1)].fill(0);
        dst
    }

    /// Return the native representation of a reference-free value.
    pub(crate) fn plain_result(&mut self, bytes: &[u8]) -> Value {
        let dst = self.result_buffer(bytes.len());
        // SAFETY: the source is external to this reusable return buffer.
        unsafe { crate::corelib::mem::copy(dst, bytes.as_ptr() as usize, bytes.len()) };
        Value::Ptr(dst)
    }

    fn index(&mut self, key: usize) -> usize {
        if let Some(i) = self.stacks.iter().position(|s| s.key == key) {
            return i;
        }
        let chunk = self.pool.pop().unwrap_or_else(|| zeroed_chunk(CHUNK));
        self.stacks.push(Stack { key, chunks: vec![chunk], cur: 0, off: 0, top: 0 });
        self.stacks.len() - 1
    }

    /// `size` zeroed bytes after a `header` of bytes on the stack of `key`; the address of the first
    /// body byte. A frame header records `ty` and the block below.
    fn alloc(&mut self, key: usize, size: usize, header: usize, ty: u32) -> Option<usize> {
        let at = self.index(key);
        let s = &mut self.stacks[at];
        let need = header + size;
        let (saved_cur, saved_off) = (s.cur, s.off);
        let mut start = (s.off + 15) & !15;
        if start + need > s.chunks[s.cur].len() * 16 {
            if s.cur + 1 >= MAX_CHUNKS {
                return None;
            }
            s.cur += 1;
            start = 0;
            match s.chunks.get(s.cur) {
                Some(c) if c.len() * 16 >= need => {}
                Some(_) => s.chunks[s.cur] = zeroed_chunk(need.max(CHUNK)),
                None => s.chunks.push(zeroed_chunk(need.max(CHUNK))),
            }
        }
        let base = s.chunks[s.cur].as_ptr() as usize + start;
        s.off = start + need;
        let (end_cur, end_off) = (s.cur, s.off);
        let body = base + header;
        // SAFETY: the chunk holds `start + need` bytes and is not moved while a frame uses it.
        unsafe {
            std::ptr::write_bytes(body as *mut u8, 0, size);
            if header >= FRAME_HEADER {
                ((body - header::SAVED_CUR) as *mut u32).write(saved_cur as u32);
                ((body - header::SAVED_OFF) as *mut u32).write(saved_off as u32);
                ((body - header::PREV) as *mut usize).write(s.top);
                ((body - header::TYPE) as *mut u32).write(ty);
                s.top = body;
            }
            // A headerless localloc belongs to the current method until it
            // returns, including across catch and finally. Update the owner's
            // mark even when the new region starts in a different chunk.
            if s.top != 0 {
                ((s.top - header::END_CUR) as *mut u32).write(end_cur as u32);
                ((s.top - header::END_OFF) as *mut u32).write(end_off as u32);
            }
        }
        Some(body)
    }

    /// Drop the (emptied) stack of `key`, keeping its chunks in the pool.
    fn retire(&mut self, key: usize) {
        if let Some(at) = self.stacks.iter().position(|s| s.key == key) {
            let s = self.stacks.swap_remove(at);
            for c in s.chunks {
                if c.len() * 16 == CHUNK && self.pool.len() < POOLED_CHUNKS {
                    self.pool.push(c);
                }
            }
        }
    }

    /// The body of the innermost live frame block of `key`, 0 when there is none.
    fn top(&self, key: usize) -> usize {
        self.stacks.iter().find(|s| s.key == key).map_or(0, |s| s.top)
    }

    /// The type and the block below of the block whose body is `body`.
    ///
    /// # Safety
    /// `body` is a live frame block.
    unsafe fn link(body: usize) -> (u32, usize) {
        (((body - header::TYPE) as *const u32).read(), ((body - header::PREV) as *const usize).read())
    }

    fn set_top(&mut self, key: usize, body: usize) {
        if let Some(s) = self.stacks.iter_mut().find(|s| s.key == key) {
            s.top = body;
        }
    }

    /// Give back deeper frames once unlinked. Keep this frame and all its local allocations.
    ///
    /// # Safety
    /// `body` is a live frame block of `key`.
    unsafe fn trim(&mut self, key: usize, body: usize) {
        if let Some(s) = self.stacks.iter_mut().find(|s| s.key == key) {
            s.cur = ((body - header::END_CUR) as *const u32).read() as usize;
            s.off = ((body - header::END_OFF) as *const u32).read() as usize;
            s.top = body;
        }
    }

    /// Give back the frame block whose body is `body`, and everything allocated after it. A stack
    /// left without blocks returns its chunks to the pool.
    ///
    /// # Safety
    /// `body` is a live frame block of `key` with no live block above it.
    unsafe fn release(&mut self, key: usize, body: usize) {
        let Some(at) = self.stacks.iter().position(|s| s.key == key) else { return };
        let s = &mut self.stacks[at];
        s.cur = ((body - header::SAVED_CUR) as *const u32).read() as usize;
        s.off = ((body - header::SAVED_OFF) as *const u32).read() as usize;
        s.top = ((body - header::PREV) as *const usize).read();
        if s.top == 0 {
            self.retire(key);
        }
    }
}
/// Zero the reference words at `refs` of the block at `body`, releasing what they hold.
///
/// # Safety
/// `body` addresses a block with those reference offsets.
unsafe fn release_refs(body: usize, refs: &[u32]) {
    for &o in refs {
        let w = crate::corelib::mem::read::<usize>(body + o as usize);
        if w != 0 {
            crate::corelib::mem::write::<usize>(body + o as usize, 0);
            release_word(w);
        }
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

/// `memmove` of `n` elements of `size` bytes whose references are at `refs`: the references
/// gained are retained and the ones overwritten released.
///
/// # Safety
/// Both ranges hold `n` valid elements of that layout.
pub unsafe fn copy_elements(dst: usize, src: usize, n: usize, size: usize, refs: &[u32]) {
    if n == 0 || dst == src {
        return;
    }
    if !refs.is_empty() {
        for e in 0..n {
            for &o in refs {
                let w = crate::corelib::mem::read::<usize>(src + e * size + o as usize);
                if w != 0 {
                    retain_word(w);
                }
            }
        }
        for e in 0..n {
            for &o in refs {
                let w = crate::corelib::mem::read::<usize>(dst + e * size + o as usize);
                if w != 0 {
                    release_word(w);
                }
            }
        }
    }
    crate::corelib::mem::copy(dst, src, n * size);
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

pub(crate) fn address(v: &Value) -> Option<usize> {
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

    /// What a `LDSFLD` or `LDSFLDA` writes for good: the value of a `readonly` field, or the
    /// address of a field that has its storage, once the type's initializer is done.
    pub(crate) fn fixed_static(&self, i: &Insn) -> Option<Value> {
        let op = i.opcode();
        if !matches!(op, extops::LDSFLD | extops::LDSFLDA) {
            return None;
        }
        let f = FieldId(i.aux);
        let fd = self.ts.field(f);
        let ty = self.ts.ty(fd.owner);
        // Every thread has its own value of a thread static, in the same slot.
        if !matches!(ty.init.get(), crate::types::InitState::Done) || self.ts.field_has_attribute(f, "System.ThreadStaticAttribute") {
            return None;
        }
        let v = ty.statics.borrow().get(fd.slot as usize)?.clone();
        match (&v, &fd.ty) {
            (Value::Cell(_), _) if op == extops::LDSFLDA => Self::static_slot(&v).map(|s| Value::Ptr(s.address())),
            // A struct's holder is written in place, never replaced.
            (Value::Obj(_), SigType::ValueType(_) | SigType::GenericInst { value_type: true, .. }) => {
                (op == extops::LDSFLDA).then(|| obj_of(&v).map(|o| Value::Ptr(o.body() as usize)))?
            }
            (Value::Cell(_), _) => None,
            _ => (op == extops::LDSFLD && fd.is_init_only()).then_some(v),
        }
    }

    /// Store `v` in the static field `f` (the type must already be initialised).
    pub(crate) fn store_static(&mut self, f: FieldId, v: Value) {
        let (owner, slot) = {
            let fd = self.ts.field(f);
            (fd.owner, fd.slot as usize)
        };
        let cell = self.ts.statics_of(owner).borrow()[slot].clone();
        if let Some(s) = Self::static_slot(&cell) {
            s.set(&v);
        } else {
            self.ts.statics_of(owner).borrow_mut()[slot] = v;
        }
    }

    /// Address a nonliteral static after class initialization. Reflection
    /// and ldsflda share the same holder even when a byref already exists.
    pub(crate) fn static_address(&mut self, f: FieldId) -> R<usize> {
        let (owner, slot, asm, ty) = {
            let fd = self.ts.field(f);
            (fd.owner, fd.slot as usize, fd.asm, fd.ty.clone())
        };
        let existing = self.ts.statics_of(owner).borrow()[slot].clone();
        if let Some(s) = Self::static_slot(&existing) {
            return Ok(s.address());
        }
        let layout = self.ts.field_layout(asm, &ty);
        let st = self.lift(layout)?.store;
        if st != Store::Struct {
            let data = ObjData::Static(StaticSlot::new(st, &existing));
            let cell = Value::Cell(crate::heap::alloc(crate::heap::NO_TYPE, data));
            let p = Self::static_slot(&cell).expect("new static slot").address();
            self.ts.statics_of(owner).borrow_mut()[slot] = cell;
            return Ok(p);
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
        Ok(o.body() as usize)
    }

    /// The producer of a TypedReference keeps the pointed-to storage live.
    /// The raw handle is checked separately, before using that address.
    pub(crate) fn typed_reference(&mut self, v: &Value) -> R<(usize, i64)> {
        let src = self.target(v)?;
        // SAFETY: the CLR layout checked for mkrefany has two native words.
        unsafe {
            Ok((crate::corelib::mem::read::<usize>(src), crate::corelib::mem::read::<i64>(src + 8)))
        }
    }

    pub(crate) fn typed_reference_type(&mut self, handle: i64) -> R<Option<TypeId>> {
        if handle == 0 {
            return Ok(None);
        }
        let ty = (0..self.ts.type_count()).map(|n| TypeId(n as u32))
            .find(|&id| self.type_handle(id).as_integer() == Some(handle));
        match ty {
            Some(id) => Ok(Some(id)),
            None => self.bad_program("invalid typed reference"),
        }
    }

    fn static_slot(cell: &Value) -> Option<&StaticSlot> {
        let Value::Cell(g) = cell else { return None };
        // SAFETY: the slot remains in this cell, and all writes use its
        // interior-mutable word. The statics table owns the cell.
        match unsafe { payload(g) }.data() {
            ObjData::Static(slot) => Some(slot),
            _ => None,
        }
    }

    pub(crate) fn load_static_cell(cell: &Value) -> Value {
        Self::static_slot(cell).expect("an addressable static field").get()
    }

    /// The hasValue and value offsets and the type argument for Nullable<T>.
    pub(crate) fn nullable_parts(&mut self, t: TypeId) -> R<Option<(usize, usize, TypeId)>> {
        if self.ts.ty(t).mt.flags & crate::types::method_table::flags::CATEGORY_MASK != crate::types::method_table::flags::CATEGORY_NULLABLE {
            return Ok(None);
        }
        let inner = self.ts.ty(t).generic_args[0];
        let r = self.ts.ensure_layout(inner);
        self.lift(r)?;
        let (mut has_value, mut value) = (0, 0);
        for f in self.ts.ty(t).fields.clone() {
            let fd = self.ts.field(f);
            match &*fd.name {
                "hasValue" => has_value = fd.offset as usize,
                "value" => value = fd.offset as usize,
                _ => {}
            }
        }
        Ok(Some((has_value, value, inner)))
    }

    /// Release the blocks above `body` on the stack of `key`: the frames an exception unwound
    /// through without running their epilogue.
    fn unwind_frames(&mut self, key: usize, body: usize) {
        loop {
            let top = self.vt.top(key);
            if top == body || top == 0 {
                break;
            }
            // SAFETY: `top` is a live frame block of this stack.
            let (ty, prev) = unsafe { State::link(top) };
            let (_, refs) = self.struct_facts(TypeId(ty));
            // SAFETY: as above; the references of the block are released once.
            unsafe { release_refs(top, refs) };
            self.vt.set_top(key, prev);
        }
    }

    /// A process can exit with suspended background threads or awaits.
    /// Drop their embedded references while type layouts still exist.
    pub(crate) fn release_frame_stacks(&mut self) {
        while let Some(stack) = self.vt.stacks.last() {
            self.frame_stack_restore((stack.key, 0));
        }
    }

    /// The position of the frame stack of the running thread, to give back with
    /// [Runtime::frame_stack_restore] after managed code a native called failed.
    pub(crate) fn frame_stack_mark(&mut self) -> (usize, usize) {
        let key = self.th as usize;
        (key, self.vt.top(key))
    }

    pub(crate) fn frame_stack_restore(&mut self, mark: (usize, usize)) {
        let (key, body) = mark;
        self.unwind_frames(key, body);
        if body != 0 {
            // SAFETY: body was the top block when the mark was taken and is still live.
            unsafe { self.vt.trim(key, body) };
        } else {
            self.vt.retire(key);
        }
    }

    #[inline]
    fn struct_facts(&self, t: TypeId) -> (usize, &[u32]) {
        let td = self.ts.ty(t);
        (td.obj.size.get() as usize, td.mt.ref_offsets())
    }

    /// `Lang::storage`: frame blocks and struct returns. An async body's block is an object.
    pub(crate) fn frame_storage(&self, i: &Insn) -> Option<Storage> {
        Some(match i.opcode() {
            extops::FRAME if i.aux & FRAME_HEAP == 0 => {
                let (size, refs) = self.struct_facts(TypeId(i.aux));
                Storage::Open { bytes: size as u32, counted: !refs.is_empty() }
            }
            extops::FRAME_END => Storage::Close,
            extops::RETV if self.struct_facts(TypeId(i.aux)).1.is_empty() => Storage::Return,
            extops::TAKE if i.c() != 0 => Storage::Take,
            extops::LEA => Storage::Address,
            extops::XFER => Storage::Transfer { count: i.b() as u8 },
            extops::ADOPT => Storage::Adopt,
            _ => return None,
        })
    }

    pub(crate) fn frame_part(&self, open: &Insn, a: u8, anchor: u8, at: u32) -> [Insn; 2] {
        let (size, refs) = self.struct_facts(TypeId(open.aux));
        let plain = if refs.is_empty() { u8::try_from(size).unwrap_or(0) } else { 0 };
        let op = |op: u8, b: u8, c: u8, aux| Insn { word: u32::from_le_bytes([op, a, b, c]), aux, aux2: 0, len: 2 };
        [op(extops::LEA, anchor, 0, at), op(extops::ZERO, 0, plain, open.aux)]
    }

    pub(crate) fn grown_frame(&mut self, bytes: u32, parts: &[(u32, Insn)]) -> u32 {
        let refs: Vec<u32> = parts.iter().flat_map(|(at, i)| self.struct_facts(TypeId(i.aux)).1.iter().map(move |r| at + r)).collect();
        self.ts.frame_type(bytes, &refs).0
    }

    // Frame operations that need the current thread identity but cannot
    // invoke user code. The full extension owns exceptions and heap anchors.
    pub(crate) unsafe fn fast_frame(&mut self, key: usize, i: &Insn, regs: *mut Value) -> bool {
        let dst = regs.add(i.a());
        let addr = match i.opcode() {
            extops::FRAME if i.aux & FRAME_HEAP == 0 => {
                let t = TypeId(i.aux & !extops::FRAME_TRIM);
                let (size, _) = self.struct_facts(t);
                let Some(p) = self.vt.alloc(key, size, FRAME_HEADER, t.0) else { return false };
                p
            }
            extops::FRAME_END => {
                if let Value::Ptr(body) = *dst {
                    self.end_frame(key, body, *i);
                }
                return true;
            }
            extops::RETV => {
                let Value::Ptr(src) = *regs.add(i.b()) else { return false };
                if src == 0 {
                    return false;
                }
                self.return_buffer(src, *i)
            }
            _ => return false,
        };
        *dst = Value::Ptr(addr);
        true
    }

    fn end_frame(&mut self, key: usize, body: usize, i: Insn) {
        self.unwind_frames(key, body);
        if i.aux & extops::FRAME_TRIM != 0 {
            // SAFETY: the block of this frame is still allocated.
            unsafe { self.vt.trim(key, body) };
            return;
        }
        let (_, refs) = self.struct_facts(TypeId(i.aux & !FRAME_HEAP & !extops::FRAME_TRIM));
        // SAFETY: the block of this frame is still allocated; its references are released once.
        unsafe {
            release_refs(body, refs);
            self.vt.release(key, body);
        }
    }

    fn return_buffer(&mut self, src: usize, i: Insn) -> usize {
        let td = self.ts.ty(TypeId(i.aux));
        let size = td.obj.size.get() as usize;
        let refs = td.mt.ref_offsets();
        let dst = self.vt.result_buffer(size);
        // SAFETY: the buffer holds `size` bytes; its old contents are borrowed, so only
        // the new references are counted.
        unsafe {
            crate::corelib::mem::copy(dst, src, size);
            for &o in refs {
                let w = crate::corelib::mem::read::<usize>(dst + o as usize);
                if w != 0 {
                    retain_word(w);
                }
            }
        }
        dst
    }

    /// A failed synchronized exit discards an otherwise successful return.
    pub(crate) fn discard_return_buffer(&mut self, ty: TypeId, address: usize) {
        if address == self.vt.retbuf.as_ptr() as usize {
            let (_, refs) = self.struct_facts(ty);
            // SAFETY: the matching RETV wrote this buffer and retained each
            // reference once. There is no caller left to consume it.
            unsafe { release_refs(address, refs) };
        }
    }

    /// Consume the result of a struct call. RETV retained the reference
    /// words in the return buffer, so move those counts to the destination.
    /// A native may instead return borrowed storage, in which case acquire
    /// fresh counts. A nullable's value can start partway into the buffer.
    ///
    /// # Safety
    /// Both pointers address nonoverlapping, initialized values of the
    /// laid-out type `t`. Consume the result once, before the next call.
    pub(crate) unsafe fn take_struct_result(&self, t: TypeId, dst: usize, src: usize) {
        let (size, refs) = self.struct_facts(t);
        let buf = self.vt.retbuf.as_ptr() as usize;
        if refs.is_empty() || src.checked_sub(buf).and_then(|off| off.checked_add(size))
            .is_some_and(|end| end <= self.vt.retbuf.len() * 8)
        {
            release_refs(dst, refs);
            crate::corelib::mem::copy(dst, src, size);
        } else {
            copy_value(dst, src, size, refs);
        }
    }

    pub(crate) fn exec_value_op(&mut self, th: &mut VmThread, i: Insn, base: usize) -> R<()> {
        let key = th as *mut VmThread as usize;
        let (a, b, c) = (base + i.a(), base + i.b(), base + i.c());
        match i.opcode() {
            extops::PIN => {
                let owners = crate::heap::pin_union(th.slot(b), th.slot(c));
                th.set_slot(a, owners);
            }
            extops::FRAME => {
                let t = TypeId(i.aux & !FRAME_HEAP & !extops::FRAME_TRIM);
                let (size, _) = self.struct_facts(t);
                let anchor = if i.aux & FRAME_HEAP != 0 {
                    Value::Obj(alloc_object(&self.ts.ty(t).mt))
                } else {
                    match self.vt.alloc(key, size, FRAME_HEADER, t.0) {
                        Some(p) => Value::Ptr(p),
                        None => return Err(self.exc(RtExc::StackOverflow)),
                    }
                };
                th.set_slot(a, anchor);
            }
            extops::FRAME_END => {
                if let Value::Ptr(body) = *th.slot(a) {
                    self.end_frame(key, body, i);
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
                // A zero-length block operation does not dereference either address.
                if n == 0 { return Ok(()); }
                let (dst, src) = (self.target(th.slot(a))?, self.target(th.slot(b))?);
                // SAFETY: the program asks for `n` valid bytes at both addresses.
                unsafe { crate::corelib::mem::copy(dst, src, n) };
            }
            extops::ZERO if i.aux == extops::BLOCK => {
                let n = th.slot(c).as_integer().unwrap_or(0) as usize;
                if n == 0 { return Ok(()); }
                let byte = th.slot(b).as_integer().unwrap_or(0) as u8;
                let dst = self.target(th.slot(a))?;
                // SAFETY: as above.
                unsafe { crate::corelib::mem::fill(dst, byte, n) };
            }
            extops::COPY if i.aux & extops::ELEMS != 0 => {
                let n = th.slot(c).as_integer().unwrap_or(0) as usize;
                if n == 0 { return Ok(()); }
                let (dst, src) = (self.target(th.slot(a))?, self.target(th.slot(b))?);
                let (size, refs) = self.struct_facts(TypeId(i.aux & !extops::ELEMS));
                // SAFETY: the program asks for `n` valid elements at both addresses.
                unsafe { copy_elements(dst, src, n, size, refs) };
            }
            extops::COPY => {
                let (dst, src) = (self.target(th.slot(a))?, self.target(th.slot(b))?);
                let (size, refs) = self.struct_facts(TypeId(i.aux));
                // SAFETY: both pointers address structs of the type.
                unsafe { copy_value(dst, src, size, refs) };
            }
            extops::ZERO => {
                let dst = self.target(th.slot(a))?;
                let (size, refs) = self.struct_facts(TypeId(i.aux));
                // SAFETY: the pointer addresses a struct of the type.
                unsafe { zero_value(dst, size, refs) };
            }
            extops::LDIND => {
                let p = self.target(th.slot(b))?;
                let st = Store::from_u8(i.aux as u8);
                // SAFETY: the pointer addresses a value of the storage kind.
                let old = unsafe { load(p as *const u8, st) };
                let operand = th.slot(c);
                let result = if i.aux & extops::ATOMIC_XCHG != 0 {
                    unsafe { store(p as *mut u8, st, operand) };
                    old
                } else if i.aux & extops::ATOMIC_ADD != 0 {
                    let new = match crate::arith::binary(crate::extops::AOp::Add, &old, operand) {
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
                        unsafe { store(p as *mut u8, st, operand) };
                    }
                    old
                } else {
                    old
                };
                th.set_slot(a, result);
            }
            extops::STIND => {
                let p = self.target(th.slot(a))?;
                // SAFETY: as above.
                unsafe { store(p as *mut u8, Store::from_u8(i.aux as u8), th.slot(b)) };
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
                let src = self.target(th.slot(b))?;
                let t = TypeId(i.aux);
                if let Some((has_value, value, inner)) = self.nullable_parts(t)? {
                    // SAFETY: `src` holds a `Nullable<T>`.
                    let present = unsafe { crate::corelib::mem::read::<u8>(src + has_value) } != 0;
                    if !present {
                        th.set_slot(a, Value::Null);
                        return Ok(());
                    }
                    let (size, refs) = self.struct_facts(inner);
                    let g = alloc_object(&self.ts.ty(inner).mt);
                    // SAFETY: the box has room for a `T`; `src + value` holds one.
                    unsafe { copy_value(payload(&g).body() as usize, src + value, size, refs) };
                    th.set_slot(a, Value::Obj(g));
                    return Ok(());
                }
                let (size, refs) = self.struct_facts(t);
                let g = alloc_object(&self.ts.ty(t).mt);
                // SAFETY: the box has room for the struct; `src` holds one.
                unsafe { copy_value(payload(&g).body() as usize, src, size, refs) };
                th.set_slot(a, Value::Obj(g));
            }
            extops::MKREFANY => {
                let dst = self.target(th.slot(a))?;
                let handle = self.type_handle(TypeId(i.aux));
                // SAFETY: the translator reserved a TypedReference with two
                // native slots. The pointer's owner stays pinned by its producer.
                unsafe {
                    store(dst as *mut u8, Store::Ptr, th.slot(b));
                    store((dst + 8) as *mut u8, Store::NInt, &handle);
                }
            }
            extops::REFANYVAL | extops::REFANYTYPE => {
                let (data, handle) = self.typed_reference(th.slot(b))?;
                let value = if i.opcode() == extops::REFANYVAL {
                    if self.type_handle(TypeId(i.aux)).as_integer() != Some(handle) {
                        return Err(self.exc(RtExc::InvalidCast("Typed reference has a different type.".into())));
                    }
                    Value::Ptr(data)
                } else if let Some(ty) = self.typed_reference_type(handle)? {
                    self.type_object(ty)?
                } else {
                    Value::Null
                };
                th.set_slot(a, value);
            }
            extops::UNBOXV => {
                let v = th.slot(b).clone();
                let t = TypeId(i.aux);
                if let Some((has_value, value, inner)) = self.nullable_parts(t)? {
                    if i.c() == 0 {
                        return self.bad_program("nullable unbox requires local storage");
                    }
                    if !v.is_null() && self.type_of_value(&v) != Some(inner) {
                        return Err(self.cast_failure(&v, inner));
                    }
                    let dst = self.target(th.slot(a))?;
                    let (size, refs) = self.struct_facts(t);
                    // SAFETY: the translator reserved a separate Nullable<T> home.
                    // Release references from a previous trip through this site.
                    unsafe { zero_value(dst, size, refs) };
                    if !v.is_null() {
                        let (bytes, inner_refs) = self.struct_facts(inner);
                        let o = obj_of(&v).expect("a managed box");
                        // SAFETY: the live box holds T. The zeroed nullable owns
                        // the copied fields independently of the source box.
                        unsafe {
                            crate::corelib::mem::write::<u8>(dst + has_value, 1);
                            copy_value(dst + value, o.body() as usize, bytes, inner_refs);
                        }
                    }
                    return Ok(());
                }
                if v.is_null() {
                    return self.null_ref();
                }
                if self.type_of_value(&v) != Some(t) {
                    return Err(self.cast_failure(&v, t));
                }
                let o = obj_of(&v).expect("a managed box");
                if i.c() == 0 {
                    th.set_slot(a, Value::Ptr(o.body() as usize));
                } else {
                    let dst = self.target(th.slot(a))?;
                    let (size, refs) = self.struct_facts(t);
                    // SAFETY: the exact type was checked above. The box is
                    // rooted by v until all reference fields have been copied.
                    unsafe { copy_value(dst, o.body() as usize, size, refs) };
                }
            }
            extops::RETV => {
                let src = self.target(th.slot(b))?;
                th.set_slot(a, Value::Ptr(self.return_buffer(src, i)));
            }
            extops::TAKE => {
                let (dst, src) = (self.target(th.slot(a))?, self.target(th.slot(b))?);
                // SAFETY: the translator reserved a separate home and consumes
                // each returned struct once, before making another call.
                unsafe { self.take_struct_result(TypeId(i.aux), dst, src) };
            }
            extops::LOCALLOC => {
                let Some(n) = th.slot(b).as_integer() else {
                    return self.bad_program("localloc requires an integer size");
                };
                if !(0..=i32::MAX as i64).contains(&n) {
                    return Err(self.exc(RtExc::Overflow));
                }
                // localloc of zero produces a null native pointer. Do not give
                // a subsequent write access to the next frame allocation.
                if n == 0 {
                    th.set_slot(a, Value::NInt(0));
                    return Ok(());
                }
                match self.vt.alloc(key, n as usize, 0, 0) {
                    Some(p) => th.set_slot(a, Value::NInt(p as i64)),
                    None => return Err(self.exc(RtExc::StackOverflow)),
                }
            }
            #[cfg(not(feature = "interop"))]
            extops::FNPTR if i.aux != 0 => return Err(crate::pinvoke::unsupported(self)),
            #[cfg(feature = "interop")]
            extops::FNPTR if i.aux != 0 => {
                let addr = match th.slot(b) {
                    Value::Ptr(p) => *p as u64,
                    v => v.as_integer().unwrap_or(0) as u64,
                };
                let f = crate::pinvoke::calli_target(self, i.aux - 1, addr)?;
                th.set_slot(a, f);
            }
            extops::FNPTR => {
                use crate::delegates::FnPtr;
                let v = match th.slot(b) {
                    // A function pointer stored in a typed field or local
                    // loads as a pointer even though ldftn produces a nint.
                    Value::Ptr(p) => *p as i64,
                    v => v.as_integer().unwrap_or(0),
                };
                let Some(p) = FnPtr::decode(v) else { return self.null_ref() };
                if p.encode() != v {
                    return self.bad_program("invalid managed function pointer");
                }
                if let FnPtr::Method(m) = p {
                    if m.0 as usize >= self.ts.method_count() {
                        return self.bad_program("invalid managed function pointer");
                    }
                    if i.c() != 0 && self.on_value_type(m) {
                        let receiver = th.slot(c).clone();
                        let Some(o) = obj_of(&receiver) else { return self.null_ref() };
                        let owner = self.ts.method(m).owner;
                        if o.type_id() != owner {
                            return Err(self.cast_failure(&receiver, owner));
                        }
                        // The caller pins the original box across the call.
                        // Use the body accessor even for external allocations.
                        th.set_slot(c, Value::Ptr(o.body() as usize));
                    }
                }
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
        let a = s.alloc(1, 40, FRAME_HEADER, 0).unwrap();
        let b = s.alloc(1, 24, FRAME_HEADER, 0).unwrap();
        assert!(b > a);
        let l = s.alloc(1, 100, 0, 0).unwrap();
        assert!(l > b);
        // SAFETY: `b` and `a` came from `alloc` with frame headers, released innermost first.
        unsafe {
            s.release(1, b);
            let b2 = s.alloc(1, 24, FRAME_HEADER, 0).unwrap();
            assert_eq!(b2, b);
            s.release(1, b2);
            s.release(1, a);
        }
        assert_eq!(s.alloc(1, 40, FRAME_HEADER, 0).unwrap(), a);
    }

    #[test]
    fn large_blocks_get_their_own_chunk() {
        let mut s = State::default();
        let big = s.alloc(1, CHUNK * 2, FRAME_HEADER, 0).unwrap();
        // SAFETY: the block is `CHUNK * 2` zeroed bytes.
        unsafe { assert_eq!(*((big + CHUNK * 2 - 1) as *const u8), 0) };
        unsafe { s.release(1, big) };
        assert!(s.stacks.is_empty());
    }

    #[test]
    fn threads_end_out_of_order() {
        let mut s = State::default();
        let a1 = s.alloc(1, 32, FRAME_HEADER, 0).unwrap();
        let b1 = s.alloc(2, 32, FRAME_HEADER, 0).unwrap();
        let b2 = s.alloc(2, 32, FRAME_HEADER, 0).unwrap();
        // SAFETY: each release names the innermost live block of its stack.
        unsafe {
            s.release(1, a1);
            assert_eq!(s.top(2), b2);
            s.release(2, b2);
            assert_eq!(s.top(2), b1);
            s.release(2, b1);
        }
        assert!(s.stacks.is_empty());
    }

    #[test]
    fn trim_keeps_the_owners_dynamic_storage_across_chunks() {
        let mut s = State::default();
        let owner = s.alloc(1, 16, FRAME_HEADER, 0).unwrap();
        let first = s.alloc(1, 32, 0, 0).unwrap();
        let second = s.alloc(1, CHUNK, 0, 0).unwrap();
        let child = s.alloc(1, 64, FRAME_HEADER, 0).unwrap();
        s.alloc(1, 48, 0, 0).unwrap();
        s.set_top(1, owner);
        // SAFETY: the owner is still live. The child has been unlinked.
        unsafe { s.trim(1, owner) };
        assert_eq!(s.alloc(1, 64, FRAME_HEADER, 0).unwrap(), child);
        // SAFETY: both headers are live and are released in stack order.
        unsafe {
            s.release(1, child);
            assert_eq!(s.alloc(1, 16, 0, 0).unwrap(), child - FRAME_HEADER);
            s.release(1, owner);
        }
        assert_ne!(first, second);
        assert!(s.stacks.is_empty());
    }

    #[test]
    fn trim_forgets_the_blocks_above() {
        let mut s = State::default();
        let a = s.alloc(1, 32, FRAME_HEADER, 0).unwrap();
        let b = s.alloc(1, 32, FRAME_HEADER, 0).unwrap();
        let c = s.alloc(1, 32, FRAME_HEADER, 0).unwrap();
        assert_eq!(s.top(1), c);
        s.set_top(1, a);
        // SAFETY: `a` is live and the blocks above it were unlinked.
        unsafe { s.trim(1, a) };
        assert_eq!(s.alloc(1, 32, FRAME_HEADER, 0).unwrap(), b);
    }
}
