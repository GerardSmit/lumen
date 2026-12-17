//! Value types and pointers in the translator (P1-2): struct locals, arguments, returns and
//! temporaries, address-taking ops, `ldind` / `stind` / `ldobj` / `stobj`, `initobj`, `sizeof`,
//! `localloc`, boxing of structs and function pointer calls. The run-time model is in
//! `crate::valuetypes`.
//!
//! A struct value on the evaluation stack is a `Ptr` (kind `Val`) to its bytes; every store copies
//! them. The bytes of struct locals, address-taken locals and the temporaries that hold a struct
//! a call, `newobj`, `ldfld` or `ldobj` produced are one *frame block* (see `crate::valuetypes`),
//! laid out while translating; the register of such a local holds a pointer into it.

use cildec::{Instruction, OpCode, Operand, Token};

use super::objects::kind_of_store;
use super::*;
use crate::metadata::MethodSignature;
use crate::objects::field_aux;
use crate::types::{Store, TypeId, TypeKind};

/// The error that asks `translate` to run again with a frame block (a struct temporary was needed
/// in a method that did not plan for one).
pub(super) const NEEDS_FRAME: &str = "\0needs a frame block";

/// Where a local or argument lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Home {
    /// Its own register.
    Reg,
    /// The frame block at `off`; the register holds a pointer to it.
    Mem { off: u32, st: Store, ty: Option<TypeId> },
}

pub(super) struct Scan {
    pub addr_locals: Vec<bool>,
    pub addr_args: Vec<bool>,
    pub mutated_args: Vec<bool>,
    /// How many `stloc`s write each local.
    pub stores: Vec<u32>,
    /// Escape analysis must account for every read, including address uses.
    pub loads: Vec<u32>,
    pub local_addresses: Vec<u32>,
    pub localloc: usize,
    pub allocations: Vec<usize>,
    pub arrays: Vec<usize>,
    pub has_unbox: bool,
}

pub(super) fn scan(body: &IlBody, nargs: usize) -> Scan {
    let nlocals = body.locals.len();
    let mut s = Scan {
        addr_locals: vec![false; nlocals],
        addr_args: vec![false; nargs],
        mutated_args: vec![false; nargs],
        stores: vec![0; nlocals],
        loads: vec![0; nlocals],
        local_addresses: vec![0; nlocals],
        localloc: 0,
        allocations: Vec::new(),
        arrays: Vec::new(),
        has_unbox: false,
    };
    for (at, f) in body.insns.iter().enumerate() {
        let ins = &f.instruction;
        let var = match ins.operand {
            Operand::Var(v) => v as usize,
            _ => usize::MAX,
        };
        // cildec supplies Var for short and implied local indices as well.
        match ins.opcode.canonical() {
            OpCode::Box => s.allocations.push(at),
            OpCode::Newarr => s.arrays.push(at),
            OpCode::Newobj if body.insns.get(at + 1).is_some_and(|next| matches!(
                next.instruction.opcode.canonical(),
                OpCode::Stloc | OpCode::Dup | OpCode::Ldfld | OpCode::Ldflda | OpCode::Call | OpCode::Callvirt
            )) => s.allocations.push(at),
            OpCode::Unbox | OpCode::UnboxAny => s.has_unbox = true,
            OpCode::Stloc if var < nlocals => s.stores[var] += 1,
            OpCode::Ldloc if var < nlocals => s.loads[var] += 1,
            OpCode::Ldloca if var < nlocals => {
                s.addr_locals[var] = true;
                s.local_addresses[var] += 1;
            }
            OpCode::Ldarga if var < nargs => s.addr_args[var] = true,
            OpCode::Starg if var < nargs => s.mutated_args[var] = true,
            OpCode::Localloc => s.localloc += 1,
            _ => {}
        }
    }
    s
}

/// How a value of some type is stored through a pointer.
#[derive(Clone, Copy)]
pub(super) enum Cls {
    Struct(TypeId),
    Scalar(Store),
}

pub(super) fn indirect_access(op: OpCode) -> Option<(Store, bool)> {
    use OpCode::*;
    Some(match op {
        LdindI1 => (Store::I1, false),
        LdindU1 => (Store::U1, false),
        LdindI2 => (Store::I2, false),
        LdindU2 => (Store::U2, false),
        LdindI4 | LdindU4 => (Store::I4, false),
        LdindI8 => (Store::I8, false),
        LdindR4 => (Store::R4, false),
        LdindR8 => (Store::R8, false),
        LdindI => (Store::NInt, false),
        LdindRef => (Store::Ref, false),
        StindI1 => (Store::I1, true),
        StindI2 => (Store::I2, true),
        StindI4 => (Store::I4, true),
        StindI8 => (Store::I8, true),
        StindR4 => (Store::R4, true),
        StindR8 => (Store::R8, true),
        StindI => (Store::NInt, true),
        StindRef => (Store::Ref, true),
        _ => return None,
    })
}

fn align_up(x: u32, a: u32) -> u32 {
    x.div_ceil(a.max(1)) * a.max(1)
}

impl Translator<'_> {
    // ---- storage -----------------------------------------------------------------------------

    fn reserve(&mut self, size: u32, refs: &[u32]) -> u32 {
        let off = align_up(self.block_size, 8);
        self.block_size = off + size.max(1);
        self.block_refs.extend(refs.iter().map(|r| off + r));
        off
    }

    pub(super) fn alloc_mem(&mut self, size: u32, refs: &[u32]) -> Result<u32> {
        if self.filter.is_some() {
            return Err("a struct temporary in an exception filter is not supported".into());
        }
        if !self.has_frame {
            return Err(NEEDS_FRAME.into());
        }
        Ok(self.reserve(size, refs))
    }

    fn facts(&mut self, t: TypeId) -> Result<(u32, Vec<u32>)> {
        self.rt.ts.ensure_layout(t)?;
        let td = self.rt.ts.ty(t);
        Ok((td.obj.size.get(), td.mt.ref_offsets().to_vec()))
    }

    pub(super) fn sig_type(&mut self, asm: AsmId, sig: &SigType) -> Result<TypeId> {
        self.rt.ts.type_of_sig_in(asm, sig, &self.g.args)
    }

    /// The struct type of a `Val` signature type.
    fn struct_of_sig(&mut self, sig: &SigType) -> Result<TypeId> {
        let asm = self.asm;
        self.sig_type(asm, sig)
    }

    pub(super) fn class_of_type(&mut self, t: TypeId) -> Result<Cls> {
        self.class_of(t)
    }

    fn class_of(&mut self, t: TypeId) -> Result<Cls> {
        if let Some(p) = self.rt.ts.prim_of_type(t) {
            return Ok(Cls::Scalar(Store::of_prim(p)));
        }
        if self.rt.ts.is_value_type(t) {
            self.rt.ts.ensure_layout(t)?;
            return Ok(Cls::Struct(t));
        }
        let storage = if self.rt.ts.ty(t).kind.is_address() { Store::Ptr } else { Store::Ref };
        Ok(Cls::Scalar(storage))
    }

    fn class_of_token(&mut self, tok: Token, identity: bool) -> Result<Cls> {
        let t = if identity { self.type_operand(tok)? } else { self.rt.ts.resolve_type_token(self.asm, tok, &self.g.args)? };
        self.class_of(t)
    }

    fn store_for(&mut self, asm: AsmId, ty: &SigType, kind: Kind) -> Store {
        if let Some(p) = self.rt.ts.prim_of(ty) {
            return Store::of_prim(p);
        }
        if kind == Kind::Val || matches!(ty, SigType::ValueType(_) | SigType::Type(_)) {
            if let Ok(t) = self.sig_type(asm, ty) {
                if let Some(p) = self.rt.ts.prim_of_type(t) {
                    return Store::of_prim(p);
                }
            }
        }
        match kind {
            Kind::I4 => Store::I4,
            Kind::I8 => Store::I8,
            Kind::NI => Store::NInt,
            Kind::R4 => Store::R4,
            Kind::R8 => Store::R8,
            Kind::Ref => Store::Ref,
            Kind::Ptr => Store::Ptr,
            Kind::Val => Store::Struct,
        }
    }

    pub(super) fn arg_sig(&self, a: usize) -> Option<SigType> {
        let md = self.rt.ts.method(self.mid);
        let this = md.sig().has_this as usize;
        if a == 0 && this == 1 {
            return Some(if self.arg_kinds[0] == Kind::Ptr {
                SigType::ByRef(Box::new(SigType::Type(md.owner)))
            } else {
                SigType::Object
            });
        }
        a.checked_sub(this).and_then(|p| md.sig().params.get(p)).map(|t| crate::generics::subst(t, &self.g.args))
    }

    /// Small fields and addressable homes naturally narrow on a memory write.
    /// Register homes and the return slot need the same truncation followed
    /// by the sign or zero extension used by a load of that declaration.
    pub(super) fn narrow_int(&mut self, asm: AsmId, ty: &SigType) -> Option<u32> {
        Self::narrow_store(self.store_for(asm, ty, Kind::I4))
    }

    pub(super) fn narrow_store(st: Store) -> Option<u32> {
        Some(match st {
            Store::I1 => conv::I1,
            Store::U1 => conv::U1,
            Store::I2 => conv::I2,
            Store::U2 => conv::U2,
            _ => return None,
        })
    }

    fn narrow_var(&mut self, idx: usize) -> Option<u32> {
        let ty = if idx < self.nargs { self.arg_sig(idx)? } else { self.locals[idx - self.nargs].clone() };
        self.narrow_int(self.asm, &ty)
    }

    /// IL has one floating-point stack category and permits an int32/native
    /// int mismatch at a call. The callee sees its declared representation
    /// even when the argument was loaded at the other width. Small integers
    /// are already narrowed by the callee's register or memory home.
    pub(super) fn normalize_numeric_argument(&mut self, asm: AsmId, ty: &SigType) -> Result<()> {
        let actual = self.stack.last().ok_or("missing call argument")?.kind;
        if actual.is_float() || actual.is_int() || actual == Kind::Ptr {
            if let Some(expected) = kind_of_store(self.store_for(asm, ty, actual)) {
                self.normalize_slot(expected, None)?;
            }
        }
        Ok(())
    }

    pub(super) fn normalize_return(&mut self) -> Result<()> {
        let Some(kind) = self.ret_kind else { return Ok(()) };
        let narrow = if kind == Kind::I4 {
            let sig = crate::generics::subst(&self.rt.ts.method(self.mid).sig().ret, &self.g.args);
            let ty = if self.async_body { crate::async_rt::body_result(&sig).unwrap_or(&sig) } else { &sig };
            self.narrow_int(self.asm, ty)
        } else {
            None
        };
        self.normalize_slot(kind, narrow)
    }

    pub(super) fn normalize_slot(&mut self, kind: Kind, narrow: Option<u32>) -> Result<()> {
        let source = self.stack.last().ok_or("missing value for a store or return")?.kind;
        // CoreCLR's 64-bit importer treats int64 as native-sized. Lumen
        // keeps the two tags distinct, so a change of tag also needs a
        // conversion when the underlying bits already have the right width.
        match (kind, source, narrow) {
            (Kind::I4, Kind::I4 | Kind::I8 | Kind::NI | Kind::Ptr, Some(target)) => self.normalize_i4(target),
            (Kind::I4, Kind::I8 | Kind::NI | Kind::Ptr, None) => self.convert(conv::I4, Kind::I4),
            (Kind::NI, Kind::I4 | Kind::I8 | Kind::Ptr, _) => self.convert(conv::I, Kind::NI),
            (Kind::I8, Kind::I4 | Kind::NI | Kind::Ptr, _) => self.convert(conv::I8, Kind::I8),
            (Kind::R4, Kind::R8, _) => self.convert(conv::R4, Kind::R4),
            (Kind::R8, Kind::R4, _) => self.convert(conv::R8, Kind::R8),
            _ => Ok(()),
        }
    }

    fn normalize_i4(&mut self, target: u32) -> Result<()> {
        // Roslyn often emits the narrowing conversion itself immediately
        // before a store. Avoid repeating that conversion on a straight path.
        if let Some((pc, dst, end)) = self.last_def {
            if end == self.b.pc() && self.stack.last().is_some_and(|e| e.loc == Loc::Slot && e.kind == Kind::I4)
                && dst == self.slot(self.stack.len() - 1)?
            {
                let op = self.b.word_at(pc) as u8;
                if op == extops::CMP || (op == extops::CONV && self.b.word_at(pc + 1) & 0xff == target) {
                    return Ok(());
                }
            }
        }
        self.convert(target, Kind::I4)
    }

    pub(super) fn normalize_args(&mut self) -> Result<()> {
        for a in 0..self.nargs.min(self.anchor as usize) {
            if self.arg_kinds[a] == Kind::I4 && self.homes[a] == Home::Reg {
                if let Some(flags) = self.narrow_var(a) {
                    let r = self.arg_reg(a)?;
                    self.ext2(extops::CONV, r, r, 0, extops::with_kinds(flags, Kind::I4.tag(), None));
                }
            }
        }
        self.last_def = None;
        Ok(())
    }

    fn home_for(&mut self, kind: Kind, ty: Option<&SigType>, addr: bool, modified: bool, is_arg: bool) -> Result<Home> {
        let Some(ty) = ty else { return Ok(Home::Reg) };
        if kind == Kind::Val {
            if is_arg && !addr && !modified {
                return Ok(Home::Reg);
            }
            let t = self.struct_of_sig(ty)?;
            let (size, refs) = self.facts(t)?;
            self.has_frame = true;
            let off = self.reserve(size, &refs);
            return Ok(Home::Mem { off, st: Store::Struct, ty: Some(t) });
        }
        if !addr {
            return Ok(Home::Reg);
        }
        let st = self.store_for(self.asm, ty, kind);
        let refs: &[u32] = if st == Store::Ref { &[0] } else { &[] };
        self.has_frame = true;
        let off = self.reserve(st.size() as u32, refs);
        Ok(Home::Mem { off, st, ty: None })
    }

    pub(super) fn setup_homes(&mut self, sc: &Scan, force: bool) -> Result<()> {
        self.has_frame = force || sc.localloc > 0 || (self.filter.is_none() && !self.eh.regions.is_empty());
        let mut homes = Vec::with_capacity(self.nargs + self.locals.len());
        for a in 0..self.nargs {
            let (kind, ty) = (self.arg_kinds[a], self.arg_sig(a));
            let spill = a >= self.anchor as usize;
            homes.push(self.home_for(kind, ty.as_ref(), spill || sc.addr_args[a], sc.mutated_args[a], true)?);
        }
        for l in 0..self.locals.len() {
            let (kind, ty) = (self.local_kinds[l], self.locals[l].clone());
            let spill = self.nargs + l >= self.anchor as usize;
            homes.push(self.home_for(kind, Some(&ty), spill || sc.addr_locals[l], false, false)?);
        }
        self.homes = homes;
        self.copy_locals = (0..self.locals.len()).map(|l| sc.addr_locals[l] || sc.stores[l] > 1).collect();
        Ok(())
    }

    pub(super) fn frame_patches(&mut self) -> Result<()> {
        if !self.has_frame {
            return Ok(());
        }
        let ty = self.rt.ts.frame_type(self.block_size, &self.block_refs.clone());
        if let Some(pc) = self.frame_pc {
            self.b.set_word(pc, ty.0 | if self.async_body { extops::FRAME_HEAP } else { 0 });
        }
        for pc in std::mem::take(&mut self.frame_end_pcs) {
            self.b.set_word(pc, ty.0);
        }
        for pc in std::mem::take(&mut self.frame_trim_pcs) {
            self.b.set_word(pc, ty.0 | extops::FRAME_TRIM);
        }
        Ok(())
    }

    pub(super) fn frame_trim(&mut self) {
        if self.has_frame && self.filter.is_none() {
            self.b.ext(extops::FRAME_END, self.anchor, 0, 0);
            self.b.aux(0);
            self.frame_trim_pcs.push(self.b.pc() - 1);
            self.last_def = None;
        }
    }

    pub(super) fn frame_end(&mut self) {
        if self.has_frame && self.filter.is_none() {
            self.b.ext(extops::FRAME_END, self.anchor, 0, 0);
            self.b.aux(0);
            self.frame_end_pcs.push(self.b.pc() - 1);
            self.last_def = None;
        }
    }

    pub(super) fn prologue_storage(&mut self) -> Result<()> {
        if !self.has_frame {
            return Ok(());
        }
        self.b.ext(extops::FRAME, self.anchor, 0, 0);
        self.b.aux(0);
        self.frame_pc = Some(self.b.pc() - 1);
        for l in 0..(self.anchor as usize).saturating_sub(self.nargs) {
            if let Home::Mem { off, .. } = self.homes[self.nargs + l] {
                let r = self.local_reg(l)?;
                self.ext2(extops::LEA, r, self.anchor, 0, off);
            }
        }
        let tmp = self.slot(0)?;
        let resident = self.nargs.min(self.anchor as usize);
        if resident < self.nargs {
            if self.w + self.nargs - resident > u16::MAX as usize {
                return Err("argument area exceeds the VM frame limit".into());
            }
            self.b.abc(Op::Varargs, self.reg(self.w)?, 0, 0);
        }
        for a in 0..self.nargs {
            if let Home::Mem { off, st, ty } = self.homes[a] {
                let r = if a < resident {
                    self.arg_reg(a)?
                } else {
                    let r = self.slot(1)?;
                    self.b.abc(Op::MoveFrom, r, 0, 0);
                    self.b.aux((self.w + a - resident) as u32);
                    r
                };
                self.ext2(extops::LEA, tmp, self.anchor, 0, off);
                match ty {
                    Some(t) => self.ext2(extops::COPY, tmp, r, 0, t.0),
                    None => self.ext2(extops::STIND, tmp, r, 0, st as u32),
                }
                if a < resident {
                    self.b.abc(Op::Move, r, tmp, 0);
                }
            }
        }
        self.last_def = None;
        Ok(())
    }

    /// The register of a local or argument and its home.
    fn var(&mut self, idx: usize) -> Result<(u8, Home)> {
        if idx >= self.homes.len() {
            return Err("variable index out of range".into());
        }
        if idx >= self.anchor as usize {
            let Home::Mem { off, .. } = self.homes[idx] else { return Err("unallocated spill slot".into()) };
            let scratch = self.reg(self.w)?;
            self.ext2(extops::LEA, scratch, self.anchor, 0, off);
            return Ok((scratch, self.homes[idx]));
        }
        let r = if idx < self.nargs { self.arg_reg(idx)? } else { self.local_reg(idx - self.nargs)? };
        Ok((r, self.homes[idx]))
    }

    // ---- locals and arguments ----------------------------------------------------------------

    fn load_var(&mut self, idx: usize, kind: Kind) -> Result<()> {
        let (r, home) = self.var(idx)?;
        match home {
            Home::Reg => self.push_alias(kind, r),
            Home::Mem { st, ty: None, .. } => {
                let dst = self.push_slot(kind)?;
                self.ext2(extops::LDIND, dst, r, 0, st as u32);
            }
            Home::Mem { ty: Some(t), .. } => {
                let reused = idx < self.nargs || idx >= self.anchor as usize || self.copy_locals.get(idx - self.nargs).copied().unwrap_or(false);
                if reused && self.filter.is_none() {
                    return self.push_copy_of(r, t);
                }
                self.push_alias(Kind::Val, r)
            }
        }
        Ok(())
    }

    pub(super) fn ldloc(&mut self, l: usize) -> Result<()> {
        let kind = *self.local_kinds.get(l).ok_or("ldloc out of range")?;
        self.load_var(self.nargs + l, kind)
    }

    pub(super) fn ldarg(&mut self, a: usize) -> Result<()> {
        let kind = *self.arg_kinds.get(a).ok_or("ldarg out of range")?;
        self.load_var(a, kind)?;
        if matches!(kind, Kind::Ptr | Kind::Val) {
            self.stack.last_mut().expect("ldarg result").incoming = u32::try_from(self.cur_insn).ok();
        }
        Ok(())
    }

    fn store_var(&mut self, idx: usize, at: usize) -> Result<()> {
        // An object reference can be reinterpreted as a byref by unsafe
        // IL. Take a counted owner before the original slot can be reused.
        let kind = self.arg_or_local_kind(idx);
        if kind == Kind::Ptr && self.stack.last().is_some_and(|e| e.kind == Kind::Ref) {
            self.convert(conv::I, Kind::Ptr)?;
        } else if self.homes[idx] == Home::Reg {
            let narrow = if kind == Kind::I4 { self.narrow_var(idx) } else { None };
            self.normalize_slot(kind, narrow)?;
        }
        let (r, home) = self.var(idx)?;
        match home {
            Home::Reg => self.store_to(r, at),
            Home::Mem { st, ty: None, .. } => {
                let (_e, src) = self.pop()?;
                self.ext2(extops::STIND, r, src, 0, st as u32);
                self.last_def = None;
                Ok(())
            }
            Home::Mem { ty: Some(t), .. } => {
                let (_e, src) = self.pop()?;
                self.ext2(extops::COPY, r, src, 0, t.0);
                self.last_def = None;
                Ok(())
            }
        }
    }

    pub(super) fn stloc(&mut self, l: usize, at: usize) -> Result<()> {
        if l >= self.locals.len() {
            return Err("stloc out of range".into());
        }
        self.store_var(self.nargs + l, at)
    }

    pub(super) fn starg(&mut self, a: usize, at: usize) -> Result<()> {
        if a >= self.nargs {
            return Err("starg out of range".into());
        }
        self.store_var(a, at)
    }

    fn address_of_var(&mut self, idx: usize) -> Result<()> {
        if idx >= self.anchor as usize {
            let Home::Mem { off, .. } = self.homes[idx] else { return Err("unallocated spill slot".into()) };
            let dst = self.push_slot(Kind::Ptr)?;
            self.ext2(extops::LEA, dst, self.anchor, 0, off);
            return Ok(());
        }
        let (r, home) = self.var(idx)?;
        match home {
            Home::Reg if self.arg_or_local_kind(idx) == Kind::Ptr || self.arg_or_local_kind(idx) == Kind::Val => self.push_alias(Kind::Ptr, r),
            Home::Reg => return Err("the address of a register local".into()),
            Home::Mem { .. } => self.push_alias(Kind::Ptr, r),
        }
        Ok(())
    }

    fn arg_or_local_kind(&self, idx: usize) -> Kind {
        if idx < self.nargs {
            self.arg_kinds[idx]
        } else {
            self.local_kinds[idx - self.nargs]
        }
    }

    // ---- temporaries -------------------------------------------------------------------------

    /// Push a `Val` slot whose register points at fresh frame storage for a struct of type `t`.
    pub(super) fn push_temp(&mut self, t: TypeId) -> Result<u8> {
        let dst = self.push_slot(Kind::Val)?;
        self.temp_address(t, dst)?;
        Ok(dst)
    }

    /// All three runtime handles contain one counted reference to a
    /// descriptor. Keep it in ordinary managed struct storage across calls.
    pub(super) fn push_handle(&mut self, name: &'static str, src: u8) -> Result<()> {
        let handle = self.rt.ts.reference_handle_type(name)?;
        let dst = self.push_temp(handle)?;
        self.ext2(extops::STIND, dst, src, 0, Store::Ref as u32);
        Ok(())
    }

    fn temp_address(&mut self, t: TypeId, dst: u8) -> Result<()> {
        let (size, refs) = self.facts(t)?;
        let off = self.alloc_mem(size, &refs)?;
        self.struct_temps.push((off, t));
        self.ext2(extops::LEA, dst, self.anchor, 0, off);
        Ok(())
    }

    /// Both IL unbox and Unsafe.Unbox<T> return a mutable reference into
    /// the original box. Use one ownership and exact-type check for both.
    pub(super) fn unbox_address(&mut self, t: TypeId) -> Result<()> {
        if !self.rt.ts.is_value_type(t) {
            return Err("unbox requires a value type".into());
        }
        self.rt.ts.ensure_layout(t)?;
        let (e, b) = self.pop()?;
        if self.rt.ts.is_nullable(t) {
            // A nullable boxes as null or a boxed T. Reconstruct a
            // real local T? whose address survives subsequent calls.
            self.unbox_copy(t, b, Kind::Ptr)?;
            return Ok(());
        }
        // Unlike unbox.any this returns an interior pointer, including
        // for a primitive. Its source local may be reassigned before
        // the last access through that pointer.
        self.pin_owner(e.kind, b);
        let dst = self.push_slot(Kind::Ptr)?;
        self.ext2(extops::UNBOXV, dst, b, 0, t.0);
        Ok(())
    }

    fn unbox_copy(&mut self, t: TypeId, src: u8, kind: Kind) -> Result<()> {
        let dst = self.push_slot(kind)?;
        // A temporary box may be the sole owner of its contents. Keep its
        // register live throughout the copy, including all reference retains.
        let tmp = if src == dst { self.reg(self.w)? } else { dst };
        self.temp_address(t, tmp)?;
        self.ext2(extops::UNBOXV, tmp, src, 1, t.0);
        self.mov(dst, tmp);
        Ok(())
    }

    /// Preserve a source occupying the slot about to receive a fresh
    /// temporary address. A caller can then initialize it with COPY or STIND.
    pub(super) fn temp_for_source(&mut self, src: u8, t: TypeId) -> Result<(u8, u8)> {
        let src = if src == self.slot(self.stack.len())? {
            let w = self.reg(self.w)?;
            self.b.abc(Op::Move, w, src, 0);
            w
        } else {
            src
        };
        Ok((self.push_temp(t)?, src))
    }

    pub(super) fn push_copy_of(&mut self, src: u8, t: TypeId) -> Result<()> {
        let (dst, src) = self.temp_for_source(src, t)?;
        self.ext2(extops::COPY, dst, src, 0, t.0);
        Ok(())
    }

    /// W holds an interior address. Publishing the temporary in the
    /// owner's slot before COPY could release the last count on the array
    /// or object, including its fields. Stage only the new address in W+1.
    pub(super) fn copy_interior(&mut self, t: TypeId, (e, owner): (Ent, u8)) -> Result<()> {
        let src = self.reg(self.w)?;
        let dst = self.push_slot(Kind::Val)?;
        let tmp = if e.kind == Kind::Ref && dst == owner { self.reg(self.w + 1)? } else { dst };
        self.temp_address(t, tmp)?;
        self.ext2(extops::COPY, tmp, src, 0, t.0);
        self.mov(dst, tmp);
        Ok(())
    }

    /// The result of a call returning struct `t` (in the window register) as a new temporary.
    pub(super) fn take_result(&mut self, t: TypeId) -> Result<()> {
        let w = self.reg(self.w)?;
        // A return buffer is already in the caller's result format. Its
        // lifetime ends at the next call, so only forward across a direct
        // fallthrough to a return with no other predecessor. Keep the
        // normal ownership path for managed fields, pins and handlers.
        let next = self.cur_insn + 1;
        if self.ret_ty == Some(t) && self.stack.is_empty() && !self.transfers
            && self.filter.is_none() && self.eh.regions.is_empty() && !self.async_body
            && self.body.insns.get(next).is_some_and(|ins| ins.instruction.opcode == OpCode::Ret)
            && !self.leaders[next] && !self.g.plan.dead[next] && self.skip == 0
            && !self.rt.debug.attached() && self.facts(t)?.1.is_empty()
        {
            self.push_alias(Kind::Val, w);
            return Ok(());
        }
        let dst = self.push_temp(t)?;
        self.ext2(extops::TAKE, dst, w, 0, t.0);
        Ok(())
    }

    /// Emit the return of the struct on top of the stack through the return buffer.
    pub(super) fn return_struct(&mut self, src: u8) -> Result<u8> {
        let t = self.ret_ty.ok_or("a struct return without a struct type")?;
        let w = self.reg(self.w)?;
        // Only take_result can alias a value to the call window.
        if src != w {
            self.ext2(extops::RETV, w, src, 0, t.0);
        }
        Ok(w)
    }

    // ---- fields ------------------------------------------------------------------------------

    /// A managed class starts eight bytes before its payload. A byref,
    /// struct or privately constructed record already addresses that payload.
    fn field_operand(&mut self, f: FieldId, base: Kind, address: bool) -> Result<u32> {
        let owner = self.rt.ts.field(f).owner;
        self.rt.ts.ensure_layout(owner)?;
        let fd = self.rt.ts.field(f);
        if fd.is_static() {
            return Err("instance access to a static field".into());
        }
        let from_ptr = matches!(base, Kind::Ptr | Kind::Val | Kind::NI) || (address && base == Kind::I8);
        let at = if from_ptr || (self.rt.ts.is_value_type(owner) && base != Kind::Ref) {
            fd.offset
        } else {
            8 + fd.offset
        };
        let store = if address { Store::NInt } else { fd.store };
        field_aux(at, store, from_ptr).ok_or_else(|| "field offset out of range".into())
    }

    /// Also used by a generated field accessor. Keep the receiver rooted
    /// until the caller adopts the returned interior pointer.
    pub(super) fn field_address(&mut self, f: FieldId) -> Result<()> {
        if self.rt.ts.field(f).is_static() {
            return self.ldsflda(f);
        }
        let (e, base) = self.pop()?;
        let aux = self.field_operand(f, e.kind, true)?;
        self.pin(e, base);
        let dst = self.push_slot(Kind::Ptr)?;
        self.ext2(extops::ADDR, dst, base, 0, aux);
        Ok(())
    }

    fn field_class(&mut self, f: FieldId) -> Result<Option<TypeId>> {
        let fd = self.rt.ts.field(f);
        let (owner, asm, ty) = (fd.owner, fd.asm, fd.ty.clone());
        self.rt.ts.ensure_layout(owner)?;
        if self.rt.ts.field(f).store != Store::Struct {
            return Ok(None);
        }
        Ok(Some(self.sig_type(asm, &ty)?))
    }

    /// The same access implements ldfld and an exact field-only getter.
    pub(super) fn load_field(&mut self, f: FieldId) -> Result<()> {
        let (e, base) = self.pop()?;
        let class = self.field_class(f)?;
        let aux = self.field_operand(f, e.kind, class.is_some())?;
        if let Some(t) = class {
            let w = self.reg(self.w)?;
            self.ext2(extops::ADDR, w, base, 0, aux);
            self.copy_interior(t, (e, base))?;
        } else {
            let fd = self.rt.ts.field(f);
            let (asm, ty) = (fd.asm, fd.ty.clone());
            let kind = kind_of(self.rt, asm, &ty)?;
            let dst = self.push_slot(kind)?;
            self.ext2(extops::LDFLD, dst, base, 0, aux);
        }
        Ok(())
    }

    fn store_field(&mut self, f: FieldId, kind: Kind, base: u8, value: u8) -> Result<()> {
        let class = self.field_class(f)?;
        let aux = self.field_operand(f, kind, class.is_some())?;
        if let Some(t) = class {
            let w = self.reg(self.w)?;
            self.ext2(extops::ADDR, w, base, 0, aux);
            self.ext2(extops::COPY, w, value, 0, t.0);
        } else {
            self.ext2(extops::STFLD, base, value, 0, aux);
        }
        self.last_def = None;
        Ok(())
    }

    // ---- instructions ------------------------------------------------------------------------

    fn ldind(&mut self, st: Store) -> Result<()> {
        let (_e, p) = self.pop()?;
        let kind = kind_of_store(st).ok_or("ldind of a struct")?;
        let dst = self.push_slot(kind)?;
        self.ext2(extops::LDIND, dst, p, 0, st as u32);
        Ok(())
    }

    fn stind(&mut self, st: Store) -> Result<()> {
        let (_ev, v) = self.pop()?;
        let (_ep, p) = self.pop()?;
        self.ext2(extops::STIND, p, v, 0, st as u32);
        self.last_def = None;
        Ok(())
    }

    fn sizeof_token(&mut self, tok: Token) -> Result<u32> {
        let t = self.rt.ts.resolve_type_token(self.asm, tok, &self.g.args)?;
        Ok(match self.class_of(t)? {
            Cls::Struct(t) => self.rt.ts.ty(t).obj.size.get(),
            Cls::Scalar(st) => st.size() as u32,
        })
    }

    /// Handles the instructions of this area; `false` when `ins` is not one of them (or is one of
    /// P1-1's, such as a field of a class).
    pub(super) fn value_insn(&mut self, i: usize, ins: &Instruction) -> Result<bool> {
        use OpCode::*;
        match ins.opcode {
            Ldloca | LdlocaS => {
                let Operand::Var(v) = ins.operand else { return Err("missing variable operand".into()) };
                if v as usize >= self.locals.len() {
                    return Err("ldloca out of range".into());
                }
                self.address_of_var(self.nargs + v as usize)?
            }
            Ldarga | LdargaS => {
                let Operand::Var(v) = ins.operand else { return Err("missing variable operand".into()) };
                if v as usize >= self.nargs {
                    return Err("ldarga out of range".into());
                }
                self.address_of_var(v as usize)?
            }
            Ldobj => {
                let Operand::Type(tok) = ins.operand else { return Err("bad ldobj operand".into()) };
                match self.class_of_token(tok, false)? {
                    Cls::Struct(t) => {
                        let (_e, p) = self.pop()?;
                        self.push_copy_of(p, t)?;
                    }
                    Cls::Scalar(st) => self.ldind(st)?,
                }
            }
            Stobj => {
                let Operand::Type(tok) = ins.operand else { return Err("bad stobj operand".into()) };
                match self.class_of_token(tok, false)? {
                    Cls::Struct(t) => {
                        let (_ev, v) = self.pop()?;
                        let (_ep, p) = self.pop()?;
                        self.ext2(extops::COPY, p, v, 0, t.0);
                        self.last_def = None;
                    }
                    Cls::Scalar(st) => self.stind(st)?,
                }
            }
            Cpobj => {
                let Operand::Type(tok) = ins.operand else { return Err("bad cpobj operand".into()) };
                let (_es, src) = self.pop()?;
                let (_ed, dst) = self.pop()?;
                match self.class_of_token(tok, false)? {
                    Cls::Struct(t) => self.ext2(extops::COPY, dst, src, 0, t.0),
                    Cls::Scalar(st) => {
                        let w = self.reg(self.w)?;
                        self.ext2(extops::LDIND, w, src, 0, st as u32);
                        self.ext2(extops::STIND, dst, w, 0, st as u32);
                    }
                }
                self.last_def = None;
            }
            Initobj => {
                let Operand::Type(tok) = ins.operand else { return Err("bad initobj operand".into()) };
                let (_e, p) = self.pop()?;
                match self.class_of_token(tok, false)? {
                    Cls::Struct(t) => self.ext2(extops::ZERO, p, 0, 0, t.0),
                    Cls::Scalar(st) => {
                        let w = self.reg(self.w)?;
                        self.load_number(w, Value::i4(0));
                        self.ext2(extops::STIND, p, w, 0, st as u32);
                    }
                }
                self.last_def = None;
            }
            Sizeof => {
                let Operand::Type(tok) = ins.operand else { return Err("bad sizeof operand".into()) };
                let size = self.sizeof_token(tok)? as i32;
                let r = self.push_slot(Kind::I4)?;
                self.load_number(r, Value::i4(size));
            }
            Localloc => {
                if self.async_body {
                    return Err("localloc in an async method".into());
                }
                // The size must be the whole evaluation stack, even for
                // zero bytes. A try block can extend the frame. Filters
                // and handlers cannot.
                if self.filter.is_some()
                    || self.eh.regions.iter().flat_map(|r| &r.clauses).any(|c| c.h_start <= self.eh.cur && self.eh.cur < c.h_end)
                {
                    return Err("localloc in an exception filter or handler".into());
                }
                if self.stack.len() != 1 {
                    return Err("localloc requires exactly one size operand on the stack".into());
                }
                let (size, n) = self.pop()?;
                // CIL's 64-bit layout accepts int64 as native-sized here.
                if !size.kind.is_int() {
                    return Err("localloc requires an integer size".into());
                }
                let dst = self.push_slot(Kind::NI)?;
                self.ext2(extops::LOCALLOC, dst, n, 0, 0);
            }
            Ldfld | Stfld => {
                let Operand::Field(tok) = ins.operand else { return Err("bad instance field operand".into()) };
                let f = self.rt.ts.resolve_field_token(self.asm, tok, &self.g.args)?;
                if ins.opcode == Ldfld {
                    self.load_field(f)?;
                } else {
                    let (_, v) = self.pop()?;
                    let (e, base) = self.pop()?;
                    self.store_field(f, e.kind, base, v)?;
                }
            }
            Ldflda => {
                let Operand::Field(tok) = ins.operand else { return Err("bad ldflda operand".into()) };
                let f = self.rt.ts.resolve_field_token(self.asm, tok, &self.g.args)?;
                self.field_address(f)?;
            }
            Ldsflda => {
                let Operand::Field(tok) = ins.operand else { return Err("bad ldsflda operand".into()) };
                let f = self.rt.ts.resolve_field_token(self.asm, tok, &self.g.args)?;
                self.ldsflda(f)?
            }
            Ldsfld => {
                let Operand::Field(tok) = ins.operand else { return Err("bad ldsfld operand".into()) };
                let f = self.rt.ts.resolve_field_token(self.asm, tok, &self.g.args)?;
                let Some(t) = self.static_struct(f)? else { return Ok(false) };
                let w = self.reg(self.w)?;
                self.ext2(extops::LDSFLDA, w, 0, 0, f.0);
                let dst = self.push_temp(t)?;
                self.ext2(extops::COPY, dst, w, 0, t.0);
            }
            Stsfld => {
                let Operand::Field(tok) = ins.operand else { return Err("bad stsfld operand".into()) };
                let f = self.rt.ts.resolve_field_token(self.asm, tok, &self.g.args)?;
                let Some(t) = self.static_struct(f)? else { return Ok(false) };
                let (_e, v) = self.pop()?;
                let w = self.reg(self.w)?;
                self.ext2(extops::LDSFLDA, w, 0, 0, f.0);
                self.ext2(extops::COPY, w, v, 0, t.0);
                self.last_def = None;
            }
            Ldelema => {
                let Operand::Type(tok) = ins.operand else { return Err("bad ldelema operand".into()) };
                let writable_reference = !self.body.insns[i].prefixes.readonly
                    && matches!(self.class_of_token(tok, false)?, Cls::Scalar(Store::Ref));
                let (_ei, ri) = self.pop()?;
                let (ea, ra) = self.pop()?;
                self.pin(ea, ra);
                let dst = self.push_slot(Kind::Ptr)?;
                if writable_reference {
                    // Bounds and null checks precede the covariance check. The
                    // destination can overlap the original array register.
                    let elem = self.type_operand(tok)?;
                    let w = self.reg(self.w)?;
                    self.ext2(extops::LDELEMA, w, ra, ri, 0);
                    self.ext2(extops::ARRAY_REF, ra, 0, 0, elem.0);
                    self.last_def = None;
                    self.mov(dst, w);
                } else {
                    self.ext2(extops::LDELEMA, dst, ra, ri, 0);
                }
            }
            Ldelem => {
                let Operand::Type(tok) = ins.operand else { return Err("bad ldelem operand".into()) };
                let Cls::Struct(t) = self.class_of_token(tok, false)? else { return Ok(false) };
                let (_ei, ri) = self.pop()?;
                let array = self.pop()?;
                let w = self.reg(self.w)?;
                self.ext2(extops::LDELEMA, w, array.1, ri, 0);
                self.copy_interior(t, array)?;
            }
            Stelem => {
                let Operand::Type(tok) = ins.operand else { return Err("bad stelem operand".into()) };
                let Cls::Struct(t) = self.class_of_token(tok, false)? else { return Ok(false) };
                let (_ev, rv) = self.pop()?;
                let (_ei, ri) = self.pop()?;
                let array = self.pop()?;
                let w = self.reg(self.w)?;
                self.ext2(extops::LDELEMA, w, array.1, ri, 0);
                self.ext2(extops::COPY, w, rv, 0, t.0);
                self.last_def = None;
                self.release_popped(array);
            }
            Cpblk => self.block_copy()?,
            Initblk => self.block_init()?,
            Calli => {
                let Operand::Sig(t) = ins.operand else { return Err("bad calli operand".into()) };
                let a = self.rt.ts.universe.get(self.asm).clone();
                let sig = crate::generics::subst_method_sig(&a.standalone_sig(t)?, &self.g.args);
                self.calli(&sig)?
            }
            Mkrefany => {
                let Operand::Type(tok) = ins.operand else { return Err("bad mkrefany operand".into()) };
                let ty = self.type_operand(tok)?;
                let tr = self.rt.ts.known_type("System.TypedReference")?;
                let (size, refs) = self.facts(tr)?;
                if size != 16 || !refs.is_empty() {
                    return Err("unsupported TypedReference layout".into());
                }
                let (e, src) = self.pop()?;
                if e.kind != Kind::Ptr {
                    return Err("mkrefany requires a managed pointer".into());
                }
                let tmp = self.reg(self.w)?;
                self.mov(tmp, src);
                let dst = self.push_temp(tr)?;
                self.ext2(extops::MKREFANY, dst, tmp, 0, ty.0);
            }
            Refanyval => {
                let Operand::Type(tok) = ins.operand else { return Err("bad refanyval operand".into()) };
                let ty = self.type_operand(tok)?;
                let (e, src) = self.pop()?;
                if e.kind != Kind::Val {
                    return Err("refanyval requires a typed reference".into());
                }
                let dst = self.push_slot(Kind::Ptr)?;
                self.ext2(extops::REFANYVAL, dst, src, 0, ty.0);
            }
            Refanytype => {
                let (e, src) = self.pop()?;
                if e.kind != Kind::Val {
                    return Err("refanytype requires a typed reference".into());
                }
                let tmp = self.reg(self.w)?;
                self.ext2(extops::REFANYTYPE, tmp, src, 0, 0);
                self.push_handle("System.RuntimeTypeHandle", tmp)?;
            }
            Unbox => {
                let Operand::Type(tok) = ins.operand else { return Err("bad unbox operand".into()) };
                let t = self.type_operand(tok)?;
                self.unbox_address(t)?;
            }
            Box => {
                let Operand::Type(tok) = ins.operand else { return Err("bad box operand".into()) };
                let Cls::Struct(t) = self.class_of_token(tok, true)? else { return Ok(false) };
                let (_e, b) = self.pop()?;
                let dst = self.push_slot(Kind::Ref)?;
                self.ext2(extops::BOXV, dst, b, 0, t.0);
            }
            UnboxAny => {
                let Operand::Type(tok) = ins.operand else { return Err("bad unbox.any operand".into()) };
                let Cls::Struct(t) = self.class_of_token(tok, true)? else { return Ok(false) };
                let (_e, b) = self.pop()?;
                self.unbox_copy(t, b, Kind::Val)?;
            }
            Newobj => {
                let Operand::Method(t) = ins.operand else { return Err("bad newobj operand".into()) };
                return self.newobj_struct(t);
            }

            op => match indirect_access(op) {
                Some((st, true)) => self.stind(st)?,
                Some((st, false)) => self.ldind(st)?,
                None => return Ok(false),
            },
        }
        Ok(true)
    }

    /// `constrained. T` before `callvirt m`: the receiver is a pointer to a `T`. For a value type
    /// that implements `m` the call is direct and the pointer stays `this` (`Some(target)`);
    /// otherwise the receiver becomes the object (the box, or the reference the pointer holds).
    pub(super) fn constrained_this(&mut self, ct: TypeId, m: Option<MethodId>, this: &mut u8) -> Result<Option<MethodId>> {
        let scratch = self.reg(self.w - 1)?;
        if !self.rt.ts.is_value_type(ct) {
            self.ext2(extops::LDIND, scratch, *this, 0, Store::Ref as u32);
            *this = scratch;
            return Ok(None);
        }
        if let Some(m) = m {
            self.rt.ts.ensure_dispatch(ct)?;
            // A closed generic virtual method can get its slot from the declaration.
            if self.rt.ts.method(m).is_virtual() {
                let target = self.rt.ts.virtual_target(ct, m)?;
                if self.rt.ts.method(target).owner == ct {
                    return Ok(Some(target));
                }
            }
        }
        match self.class_of(ct)? {
            Cls::Struct(t) => self.ext2(extops::BOXV, scratch, *this, 0, t.0),
            Cls::Scalar(st) => {
                self.ext2(extops::LDIND, scratch, *this, 0, st as u32);
                self.ext2(crate::extops::BOX, scratch, scratch, 0, ct.0);
            }
        }
        *this = scratch;
        Ok(None)
    }

    /// Only fuse the exact RuntimeHelpers calls. Invalid spans must throw
    /// when the call executes, so leave those on the ordinary handle path.
    pub(super) fn field_initializer(&mut self, f: FieldId, method: Token) -> Result<bool> {
        let Ok(CallTarget::Method(callee)) = self.rt.ts.resolve_callee_in(self.asm, method, &self.g.args) else {
            return Ok(false);
        };
        let core = self.rt.ts.corelib_asm()?;
        let md = self.rt.ts.method(callee);
        if md.asm != core || self.rt.ts.ty(md.owner).name.as_ref() != "System.Runtime.CompilerServices.RuntimeHelpers" {
            return Ok(false);
        }
        if md.name == "InitializeArray" {
            let (_, r) = self.pop()?;
            self.ext2(extops::INITARR, r, 0, 0, f.0);
            return Ok(true);
        }
        if md.name != "CreateSpan" || cfg!(target_endian = "big") {
            return Ok(false);
        }
        let ret = md.sig().ret.clone();
        let span_ty = self.sig_type(core, &ret)?;
        let Some(&elem) = self.rt.ts.ty(span_ty).generic_args.first() else { return Ok(false) };
        let Some((data, len)) = self.rt.ts.span_data(f, elem) else { return Ok(false) };
        let fields = self.span_fields(span_ty)?;
        let w = self.reg(self.w)?;
        let addr = data.as_ptr() as usize;
        self.load_const(w, Const::Data { field: f, len: data.len(), addr }, Value::Ptr(addr));
        self.push_span(span_ty, fields, len)?;
        Ok(true)
    }

    pub(super) fn span_fields(&mut self, span_ty: TypeId) -> Result<(u32, u32)> {
        self.rt.ts.ensure_layout(span_ty)?;
        let mut offs = (None, None);
        for &fid in &self.rt.ts.ty(span_ty).fields {
            let fd = self.rt.ts.field(fid);
            match &*fd.name {
                "_reference" => offs.0 = Some(fd.offset),
                "_length" => offs.1 = Some(fd.offset),
                _ => {}
            }
        }
        Ok((offs.0.ok_or("span without _reference")?, offs.1.ok_or("span without _length")?))
    }

    /// Construct a normal Span or ReadOnlySpan over the data pointer in W.
    pub(super) fn push_span(&mut self, span_ty: TypeId, (ref_off, len_off): (u32, u32), len: i32) -> Result<()> {
        let dst = self.push_temp(span_ty)?;
        let (w, w2) = (self.reg(self.w)?, self.reg(self.w + 1)?);
        self.max_window = self.max_window.max(2);
        self.ext2(extops::ADDR, w2, dst, 0, field_aux(ref_off, Store::NInt, true).ok_or("offset")?);
        self.ext2(extops::STIND, w2, w, 0, Store::Ptr as u32);
        self.load_number(w, Value::i4(len));
        self.ext2(extops::ADDR, w2, dst, 0, field_aux(len_off, Store::NInt, true).ok_or("offset")?);
        self.ext2(extops::STIND, w2, w, 0, Store::I4 as u32);
        self.last_def = None;
        Ok(())
    }

    fn static_struct(&mut self, f: FieldId) -> Result<Option<TypeId>> {
        let (fasm, is_static, ty, owner) = {
            let fd = self.rt.ts.field(f);
            (fd.asm, fd.is_static(), fd.ty.clone(), fd.owner)
        };
        if !is_static {
            return Ok(None);
        }
        self.rt.ts.ensure_layout(owner)?;
        if kind_of(self.rt, fasm, &ty)? != Kind::Val {
            return Ok(None);
        }
        if self.depends_on_shared(owner) {
            return Err(format!("static address in a shared instantiation: {}", super::generic::NEEDS_EXACT));
        }
        let t = self.sig_type(fasm, &ty)?;
        match self.class_of(t)? {
            Cls::Struct(t) => Ok(Some(t)),
            Cls::Scalar(_) => Ok(None),
        }
    }

    fn ldsflda(&mut self, f: FieldId) -> Result<()> {
        if self.depends_on_shared(self.rt.ts.field(f).owner) {
            return Err(format!("static address in a shared instantiation: {}", super::generic::NEEDS_EXACT));
        }
        let data = self.rt.ts.rva_data(f)?;
        let dst = self.push_slot(Kind::Ptr)?;
        match data {
            Some(d) => {
                let addr = d.as_ptr() as usize;
                self.load_const(dst, Const::Data { field: f, len: d.len(), addr }, Value::Ptr(addr));
            }
            None => self.ext2(extops::LDSFLDA, dst, 0, 0, f.0),
        }
        Ok(())
    }

    fn calli(&mut self, sig: &MethodSignature) -> Result<()> {
        if !sig.vararg_params.is_empty() || (sig.vararg && sig.unmanaged) {
            return Err("indirect calls with optional varargs are not supported".into());
        }
        let n = sig.arg_count();
        let (_f, rf) = self.pop()?;
        let site = if sig.unmanaged {
            #[cfg(feature = "interop")]
            {
                crate::pinvoke::register_calli(self.rt, self.asm, sig.clone()) + 1
            }
            #[cfg(not(feature = "interop"))]
            {
                crate::pinvoke::DISABLED_SITE
            }
        } else {
            0
        };
        let ret = if sig.returns_value() { Some(kind_of(self.rt, self.asm, &sig.ret)?) } else { None };
        let explicit = self.body.insns[self.cur_insn].prefixes.tail && !sig.unmanaged;
        let actuals = if explicit { self.stack.clone() } else { Vec::new() };
        let mut args = Vec::with_capacity(n);
        let mut params = sig.params.iter().rev();
        for _ in 0..n {
            if let Some(ty) = params.next() {
                self.normalize_numeric_argument(self.asm, ty)?;
            }
            args.push(self.pop()?);
        }
        args.reverse();
        self.max_window = self.max_window.max(n + 1);
        let w = self.reg(self.w)?;
        // ldvirtftn can resolve an interface method to a value-type body.
        // Keep the original box alive and only rewrite this call's receiver.
        let boxed = (sig.has_this && !sig.unmanaged && args[0].0.kind == Kind::Ref).then(|| args[0].1);
        let receiver = if boxed.is_some() { self.reg(self.w + 1)? } else { 0 };
        let tail = if explicit { self.tail_arguments(self.asm, sig, ret, &actuals, None)? } else { None };
        let roots = if let Some(plan) = &tail {
            self.tail_roots(plan, n, boxed)?
        } else {
            if let Some(src) = boxed {
                self.pin_owner(Kind::Ref, src);
            }
            super::objects::TailRoots::None
        };
        for (j, (_, r)) in args.iter().enumerate() {
            let dst = self.reg(self.w + 1 + j)?;
            self.b.abc(Op::Move, dst, *r, 0);
        }
        self.ext2(extops::FNPTR, w, rf, receiver, site);
        if let Some(plan) = tail {
            return self.tail_window(w, n, &plan.copies, roots);
        }
        self.b.abc(Op::Call, w, (n + 1) as u8, ret.is_some() as u8 + 1);
        self.last_def = None;
        self.adopt_pins(self.asm, sig, None);
        match ret {
            Some(Kind::Val) => {
                let rt = self.struct_of_sig(&sig.ret)?;
                self.take_result(rt)?;
            }
            Some(k) => {
                let dst = self.push_slot(k)?;
                self.mov(dst, w);
            }
            None => {}
        }
        Ok(())
    }

    /// Snapshot arguments before reusing evaluation slots. A fresh zeroed
    /// value is both the receiver of the constructor and the expression result.
    fn stage_constructor(&mut self, owner: TypeId, n: usize) -> Result<(u8, bool)> {
        let mut args = Vec::with_capacity(n);
        for _ in 0..n {
            args.push(self.pop()?);
        }
        args.reverse();
        self.max_window = self.max_window.max(n + 2);
        let this = self.reg(self.w + 1)?;
        let mut has_references = false;
        for (j, arg) in args.into_iter().enumerate() {
            let slot = self.reg(self.w + 2 + j)?;
            self.b.abc(Op::Move, slot, arg.1, 0);
            has_references |= arg.0.kind == Kind::Ref;
            // The first slot is overwritten by push_temp. The call window
            // now owns its own counts through the constructor and callbacks.
            if j != 0 {
                self.release_popped(arg);
            }
        }
        let dst = self.push_temp(owner)?;
        self.ext2(extops::ZERO, dst, 0, 0, owner.0);
        self.b.abc(Op::Move, this, dst, 0);
        Ok((this, has_references))
    }

    /// An actual call consumes its argument window. An inlined constructor
    /// leaves those copies in the caller's frame, above the next callee.
    fn finish_inline_constructor(&mut self, this: u8, n: usize, has_references: bool) {
        if has_references {
            self.b.abc(Op::LoadNil, this + 1, (n - 1) as u8, 0);
        }
    }

    pub(super) fn new_record(&mut self, ctor: &record::Constructor) -> Result<()> {
        let (this, has_references) = self.stage_constructor(ctor.owner, ctor.parameters)?;
        for store in &ctor.stores {
            let value = self.reg(self.w + 2 + store.argument)?;
            let base = if store.offset == 0 {
                this
            } else {
                // The receiver and all original arguments are above W.
                let part = self.reg(self.w)?;
                self.ext2(extops::LEA, part, this, 0, store.offset);
                part
            };
            self.store_field(store.field, Kind::Ptr, base, value)?;
        }
        self.finish_inline_constructor(this, ctor.parameters, has_references);
        // The frame owns this payload, including every counted field.
        // A dup or stloc copies the pointer, never the object's bytes.
        self.stack.last_mut().expect("staged record").kind = Kind::Ptr;
        self.last_def = None;
        Ok(())
    }

    /// `newobj` of a struct constructor: a zeroed temporary becomes `this` of the call and the
    /// result. `Ok(false)` for any other type (a class: P1-1).
    fn newobj_struct(&mut self, t: Token) -> Result<bool> {
        let target = self.rt.ts.resolve_callee_in(self.asm, t, &self.g.args)?;
        let CallTarget::Method(m) = target else { return Ok(false) };
        self.construct_struct(m, Some(t))
    }

    pub(super) fn construct_struct(&mut self, m: MethodId, token: Option<Token>) -> Result<bool> {
        let (owner, sig) = {
            let md = self.rt.ts.method(m);
            (md.owner, md.sig().clone())
        };
        if self.rt.ts.ty(owner).kind != TypeKind::Struct {
            return Ok(false);
        }
        let n = sig.params.len();
        let (this, has_references) = self.stage_constructor(owner, n)?;
        let w = self.reg(self.w)?;
        let func = self.rt.method_value(m);
        let dynamic = token.and_then(|t| self.dynamic_callee(m, t));
        let end = self.w + n + 2;
        let ctor_args: Vec<_> = (this..end as u8).collect();
        if dynamic.is_some() || !self.inline_ctor(m, &func, &ctor_args, end) {
            match dynamic {
                Some(idx) => self.emit_lookup(w, idx),
                None => self.load_const(w, Const::Method(m), func),
            }
            self.b.abc(Op::Call, w, (n + 2) as u8, 1);
        } else {
            self.finish_inline_constructor(this, n, has_references);
        }
        self.last_def = None;
        if let Some(p) = self.rt.ts.prim_of_type(owner) {
            self.ldind(Store::of_prim(p))?;
        }
        Ok(true)
    }

    /// The TypeId of the struct `sig` names (declared in `asm`).
    pub(super) fn struct_type_of(&mut self, asm: AsmId, sig: &SigType) -> Result<TypeId> {
        self.sig_type(asm, sig)
    }
}
