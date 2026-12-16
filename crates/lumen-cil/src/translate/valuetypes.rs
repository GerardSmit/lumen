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
    pub localloc: usize,
}

pub(super) fn scan(body: &IlBody, nargs: usize) -> Scan {
    let nlocals = body.locals.len();
    let mut s = Scan { addr_locals: vec![false; nlocals], addr_args: vec![false; nargs], mutated_args: vec![false; nargs], stores: vec![0; nlocals], localloc: 0 };
    for f in &body.insns {
        let ins = &f.instruction;
        let var = match ins.operand {
            Operand::Var(v) => v as usize,
            _ => usize::MAX,
        };
        let short_store = match ins.opcode {
            OpCode::Stloc0 => Some(0),
            OpCode::Stloc1 => Some(1),
            OpCode::Stloc2 => Some(2),
            OpCode::Stloc3 => Some(3),
            OpCode::Stloc | OpCode::StlocS => Some(var),
            _ => None,
        };
        if let Some(l) = short_store.filter(|&l| l < nlocals) {
            s.stores[l] += 1;
        }
        match ins.opcode {
            OpCode::Ldloca | OpCode::LdlocaS if var < nlocals => s.addr_locals[var] = true,
            OpCode::Ldarga | OpCode::LdargaS if var < nargs => s.addr_args[var] = true,
            OpCode::Starg | OpCode::StargS if var < nargs => s.mutated_args[var] = true,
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

    fn alloc_mem(&mut self, size: u32, refs: &[u32]) -> Result<u32> {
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

    pub(super) fn alloc_scratch(&mut self, size: u32) -> Result<u32> {
        self.alloc_mem(size, &[])
    }

    fn class_of(&mut self, t: TypeId) -> Result<Cls> {
        if let Some(p) = self.rt.ts.prim_of_type(t) {
            return Ok(Cls::Scalar(Store::of_prim(p)));
        }
        if self.rt.ts.is_value_type(t) {
            self.rt.ts.ensure_layout(t)?;
            return Ok(Cls::Struct(t));
        }
        Ok(Cls::Scalar(Store::Ref))
    }

    fn class_of_token(&mut self, tok: Token, identity: bool) -> Result<Cls> {
        let t = if identity { self.type_operand(tok)? } else { self.rt.ts.resolve_type_token(self.asm, tok, &self.g.args)? };
        self.class_of(t)
    }

    fn store_for(&mut self, ty: &SigType, kind: Kind) -> Store {
        if let Some(p) = self.rt.ts.prim_of(ty) {
            return Store::of_prim(p);
        }
        if kind == Kind::Val || matches!(ty, SigType::ValueType(_) | SigType::Type(_)) {
            let asm = self.asm;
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

    fn arg_sig(&self, a: usize) -> Option<SigType> {
        let md = self.rt.ts.method(self.mid);
        let this = md.sig().has_this as usize;
        if a == 0 && this == 1 {
            return Some(if self.arg_kinds[0] == Kind::Ptr {
                SigType::ByRef(Box::new(SigType::Type(md.owner)))
            } else {
                SigType::Object
            });
        }
        a.checked_sub(this).and_then(|p| md.sig().params.get(p).cloned())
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
        let st = self.store_for(ty, kind);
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
        self.load_var(a, kind)
    }

    fn store_var(&mut self, idx: usize, at: usize) -> Result<()> {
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
        let (size, refs) = self.facts(t)?;
        let off = self.alloc_mem(size, &refs)?;
        self.struct_temps.push((off, t));
        let dst = self.push_slot(Kind::Val)?;
        self.ext2(extops::LEA, dst, self.anchor, 0, off);
        Ok(dst)
    }

    /// Push a copy of the struct `t` at the pointer in register `src` (which may be the register
    /// of the slot the copy goes to).
    pub(super) fn push_copy_of(&mut self, src: u8, t: TypeId) -> Result<()> {
        let src = if src == self.slot(self.stack.len())? {
            let w = self.reg(self.w)?;
            self.b.abc(Op::Move, w, src, 0);
            w
        } else {
            src
        };
        let dst = self.push_temp(t)?;
        self.ext2(extops::COPY, dst, src, 0, t.0);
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

    fn field_aux_of(&mut self, f: FieldId, base: Kind) -> Result<u32> {
        let (owner, off) = {
            let fd = self.rt.ts.field(f);
            (fd.owner, fd.offset)
        };
        self.rt.ts.ensure_layout(owner)?;
        let off = if self.rt.ts.field(f).offset != off { self.rt.ts.field(f).offset } else { off };
        let owner_value = self.rt.ts.is_value_type(owner);
        let from_ptr = matches!(base, Kind::Ptr | Kind::Val | Kind::NI | Kind::I8);
        let at = if from_ptr || (owner_value && base != Kind::Ref) { off } else { 8 + off };
        field_aux(at, Store::NInt, from_ptr).ok_or_else(|| "field offset out of range".into())
    }

    fn field_class(&mut self, f: FieldId) -> Result<Option<TypeId>> {
        let (owner, asm, ty) = {
            let fd = self.rt.ts.field(f);
            (fd.owner, fd.asm, fd.ty.clone())
        };
        self.rt.ts.ensure_layout(owner)?;
        if self.rt.ts.field(f).store != Store::Struct {
            return Ok(None);
        }
        Ok(Some(self.sig_type(asm, &ty)?))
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
    pub(super) fn value_insn(&mut self, _i: usize, ins: &Instruction) -> Result<bool> {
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
            LdindI1 => self.ldind(Store::I1)?,
            LdindU1 => self.ldind(Store::U1)?,
            LdindI2 => self.ldind(Store::I2)?,
            LdindU2 => self.ldind(Store::U2)?,
            LdindI4 | LdindU4 => self.ldind(Store::I4)?,
            LdindI8 => self.ldind(Store::I8)?,
            LdindR4 => self.ldind(Store::R4)?,
            LdindR8 => self.ldind(Store::R8)?,
            LdindI => self.ldind(Store::NInt)?,
            LdindRef => self.ldind(Store::Ref)?,
            StindI1 => self.stind(Store::I1)?,
            StindI2 => self.stind(Store::I2)?,
            StindI4 => self.stind(Store::I4)?,
            StindI8 => self.stind(Store::I8)?,
            StindR4 => self.stind(Store::R4)?,
            StindR8 => self.stind(Store::R8)?,
            StindI => self.stind(Store::NInt)?,
            StindRef => self.stind(Store::Ref)?,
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
                let (_e, n) = self.pop()?;
                let dst = self.push_slot(Kind::NI)?;
                self.ext2(extops::LOCALLOC, dst, n, 0, 0);
            }
            Ldfld => {
                let Operand::Field(tok) = ins.operand else { return Err("bad ldfld operand".into()) };
                let f = self.rt.ts.resolve_field_token(self.asm, tok, &self.g.args)?;
                if self.rt.ts.field(f).is_static() {
                    return Ok(false);
                }
                let Some(t) = self.field_class(f)? else { return Ok(false) };
                let (e, b) = self.pop()?;
                let aux = self.field_aux_of(f, e.kind)?;
                let w = self.reg(self.w)?;
                self.ext2(extops::ADDR, w, b, 0, aux);
                let dst = self.push_temp(t)?;
                self.ext2(extops::COPY, dst, w, 0, t.0);
            }
            Stfld => {
                let Operand::Field(tok) = ins.operand else { return Err("bad stfld operand".into()) };
                let f = self.rt.ts.resolve_field_token(self.asm, tok, &self.g.args)?;
                if self.rt.ts.field(f).is_static() {
                    return Ok(false);
                }
                let Some(t) = self.field_class(f)? else { return Ok(false) };
                let (_ev, v) = self.pop()?;
                let (eb, b) = self.pop()?;
                let aux = self.field_aux_of(f, eb.kind)?;
                let w = self.reg(self.w)?;
                self.ext2(extops::ADDR, w, b, 0, aux);
                self.ext2(extops::COPY, w, v, 0, t.0);
                self.last_def = None;
            }
            Ldflda => {
                let Operand::Field(tok) = ins.operand else { return Err("bad ldflda operand".into()) };
                let f = self.rt.ts.resolve_field_token(self.asm, tok, &self.g.args)?;
                if self.rt.ts.field(f).is_static() {
                    return self.ldsflda(f).map(|_| true);
                }
                let (e, b) = self.pop()?;
                let aux = self.field_aux_of(f, e.kind)?;
                self.pin(e, b);
                let dst = self.push_slot(Kind::Ptr)?;
                self.ext2(extops::ADDR, dst, b, 0, aux);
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
                let Operand::Type(_) = ins.operand else { return Err("bad ldelema operand".into()) };
                let (_ei, ri) = self.pop()?;
                let (ea, ra) = self.pop()?;
                self.pin(ea, ra);
                let dst = self.push_slot(Kind::Ptr)?;
                self.ext2(extops::LDELEMA, dst, ra, ri, 0);
            }
            Ldelem => {
                let Operand::Type(tok) = ins.operand else { return Err("bad ldelem operand".into()) };
                let Cls::Struct(t) = self.class_of_token(tok, false)? else { return Ok(false) };
                let (_ei, ri) = self.pop()?;
                let (_ea, ra) = self.pop()?;
                let w = self.reg(self.w)?;
                self.ext2(extops::LDELEMA, w, ra, ri, 0);
                let dst = self.push_temp(t)?;
                self.ext2(extops::COPY, dst, w, 0, t.0);
            }
            Stelem => {
                let Operand::Type(tok) = ins.operand else { return Err("bad stelem operand".into()) };
                let Cls::Struct(t) = self.class_of_token(tok, false)? else { return Ok(false) };
                let (_ev, rv) = self.pop()?;
                let (_ei, ri) = self.pop()?;
                let (_ea, ra) = self.pop()?;
                let w = self.reg(self.w)?;
                self.ext2(extops::LDELEMA, w, ra, ri, 0);
                self.ext2(extops::COPY, w, rv, 0, t.0);
                self.last_def = None;
            }
            Cpblk => self.block_copy()?,
            Initblk => self.block_init()?,
            Ldtoken if self.is_create_span(_i)? => self.ldtoken_span(ins)?,
            Calli => {
                let Operand::Sig(t) = ins.operand else { return Err("bad calli operand".into()) };
                let a = self.rt.ts.universe.get(self.asm).clone();
                let sig = a.standalone_sig(t)?;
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
                let handle = self.rt.ts.known_type("System.RuntimeTypeHandle")?;
                let (size, refs) = self.facts(handle)?;
                if size != 8 || refs != [0] {
                    return Err("unsupported RuntimeTypeHandle layout".into());
                }
                let (e, src) = self.pop()?;
                if e.kind != Kind::Val {
                    return Err("refanytype requires a typed reference".into());
                }
                let tmp = self.reg(self.w)?;
                self.ext2(extops::REFANYTYPE, tmp, src, 0, 0);
                let dst = self.push_temp(handle)?;
                self.ext2(extops::STIND, dst, tmp, 0, Store::Ref as u32);
            }
            Unbox => {
                let Operand::Type(tok) = ins.operand else { return Err("bad unbox operand".into()) };
                let t = self.type_operand(tok)?;
                if !self.rt.ts.is_value_type(t) {
                    return Err("unbox requires a value type".into());
                }
                self.rt.ts.ensure_layout(t)?;
                let (e, b) = self.pop()?;
                // Unlike unbox.any this returns an interior pointer, including
                // for a primitive. Its source local may be reassigned before
                // the last access through that pointer.
                if self.pins_used >= super::pins::MAX_PINS && !self.transfers && self.filter.is_none() {
                    // Long expressions can keep many unboxed pointers on the
                    // stack. Do not recycle an earlier box's only owner.
                    let off = self.alloc_mem(Store::Ref.size() as u32, &[0])?;
                    let root = self.reg(self.w)?;
                    self.ext2(extops::LEA, root, self.anchor, 0, off);
                    self.ext2(extops::STIND, root, b, 0, Store::Ref as u32);
                } else {
                    self.pin(Ent::new(e.kind, Loc::Slot), b);
                }
                let dst = self.push_slot(Kind::Ptr)?;
                self.ext2(extops::UNBOXV, dst, b, 0, t.0);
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
                let w = self.reg(self.w)?;
                self.ext2(extops::UNBOXV, w, b, 0, t.0);
                let dst = self.push_temp(t)?;
                self.ext2(extops::COPY, dst, w, 0, t.0);
            }
            Newobj => {
                let Operand::Method(t) = ins.operand else { return Err("bad newobj operand".into()) };
                return self.newobj_struct(t);
            }

            _ => return Ok(false),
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
            if self.rt.ts.method(m).vslot.get().is_some() {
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

    /// `ldtoken field; call RuntimeHelpers.CreateSpan<T>`: the span over a field's static data.
    fn is_create_span(&mut self, i: usize) -> Result<bool> {
        let Some(next) = self.body.insns.get(i + 1).map(|f| f.instruction.clone()) else { return Ok(false) };
        let (Operand::Tok(tok), OpCode::Call, Operand::Method(m)) = (self.body.insns[i].instruction.operand.clone(), next.opcode, next.operand) else {
            return Ok(false);
        };
        if tok.table() != Some(cildec::TableId::Field) {
            return Ok(false);
        }
        match self.rt.ts.resolve_callee_in(self.asm, m, &self.g.args)? {
            CallTarget::Method(m) => Ok(self.rt.ts.method(m).name == "CreateSpan"),
            _ => Ok(false),
        }
    }

    fn ldtoken_span(&mut self, ins: &Instruction) -> Result<()> {
        let Operand::Tok(tok) = ins.operand else { return Err("bad ldtoken operand".into()) };
        let Operand::Method(m) = self.body.insns[self.cur_insn + 1].instruction.operand.clone() else { return Err("bad CreateSpan call".into()) };
        let CallTarget::Method(callee) = self.rt.ts.resolve_callee_in(self.asm, m, &self.g.args)? else { return Err("bad CreateSpan call".into()) };
        let (msig, masm) = {
            let md = self.rt.ts.method(callee);
            (md.sig().clone(), md.asm)
        };
        let span_ty = self.sig_type(masm, &msig.ret)?;
        let f = self.rt.ts.resolve_field_token(self.asm, tok, &self.g.args)?;
        let (fasm, frid, fty) = {
            let fd = self.rt.ts.field(f);
            (fd.asm, fd.rid, fd.ty.clone())
        };
        let data_ty = self.sig_type(fasm, &fty)?;
        let bytes = self.facts(data_ty)?.0 as usize;
        let data = self.rt.ts.universe.get(fasm).field_data(frid, bytes).ok_or("the span data field has no initial data")?;
        let elem = self.rt.ts.ty(span_ty).generic_args.first().copied().ok_or("CreateSpan result is not a span")?;
        let esize = match self.class_of(elem)? {
            Cls::Struct(t) => self.rt.ts.ty(t).obj.size.get() as usize,
            Cls::Scalar(st) => st.size(),
        };
        let len = (bytes / esize.max(1)) as i32;
        let (ref_off, len_off) = {
            self.rt.ts.ensure_layout(span_ty)?;
            let fields = self.rt.ts.ty(span_ty).fields.clone();
            let mut offs = (None, None);
            for fid in fields {
                let fd = self.rt.ts.field(fid);
                match &*fd.name {
                    "_reference" => offs.0 = Some(fd.offset),
                    "_length" => offs.1 = Some(fd.offset),
                    _ => {}
                }
            }
            (offs.0.ok_or("span without _reference")?, offs.1.ok_or("span without _length")?)
        };
        let dst = self.push_temp(span_ty)?;
        let (w, w2) = (self.reg(self.w)?, self.reg(self.w + 1)?);
        self.max_window = self.max_window.max(2);
        let addr = data.as_ptr() as usize;
        self.load_const(w, Const::Data { field: f, len: bytes, addr }, Value::Ptr(addr));
        self.ext2(extops::ADDR, w2, dst, 0, field_aux(ref_off, Store::NInt, true).ok_or("offset")?);
        self.ext2(extops::STIND, w2, w, 0, Store::Ptr as u32);
        self.load_number(w, Value::i4(len));
        self.ext2(extops::ADDR, w2, dst, 0, field_aux(len_off, Store::NInt, true).ok_or("offset")?);
        self.ext2(extops::STIND, w2, w, 0, Store::I4 as u32);
        self.last_def = None;
        self.skip = 1;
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
        let t = self.sig_type(fasm, &ty)?;
        match self.class_of(t)? {
            Cls::Struct(t) => Ok(Some(t)),
            Cls::Scalar(_) => Ok(None),
        }
    }

    fn ldsflda(&mut self, f: FieldId) -> Result<()> {
        let (fasm, frid, ty) = {
            let fd = self.rt.ts.field(f);
            (fd.asm, fd.rid, fd.ty.clone())
        };
        let len = if kind_of(self.rt, fasm, &ty)? == Kind::Val {
            let t = self.sig_type(fasm, &ty)?;
            self.facts(t)?.0 as usize
        } else {
            0
        };
        let data = self.rt.ts.universe.get(fasm).field_data(frid, len);
        let dst = self.push_slot(Kind::Ptr)?;
        match data {
            Some(d) => {
                let addr = d.as_ptr() as usize;
                self.load_const(dst, Const::Data { field: f, len, addr }, Value::Ptr(addr));
            }
            None => self.ext2(extops::LDSFLDA, dst, 0, 0, f.0),
        }
        Ok(())
    }

    fn calli(&mut self, sig: &MethodSignature) -> Result<()> {
        let n = sig.arg_count();
        let (_f, rf) = self.pop()?;
        let t = self.slot(self.stack.len() + n + 1)?;
        let site = if sig.unmanaged {
            let resolved = crate::generics::subst_method_sig(sig, &self.g.args);
            crate::pinvoke::register_calli(self.rt, self.asm, resolved) + 1
        } else {
            0
        };
        self.ext2(extops::FNPTR, t, rf, 0, site);
        let ret = if sig.returns_value() { Some(kind_of(self.rt, self.asm, &sig.ret)?) } else { None };
        let mut args = Vec::with_capacity(n);
        for _ in 0..n {
            args.push(self.pop()?.1);
        }
        args.reverse();
        self.max_window = self.max_window.max(n + 1);
        let w = self.reg(self.w)?;
        self.b.abc(Op::Move, w, t, 0);
        for (j, r) in args.iter().enumerate() {
            let dst = self.reg(self.w + 1 + j)?;
            self.b.abc(Op::Move, dst, *r, 0);
        }
        self.b.abc(Op::Call, w, (n + 1) as u8, ret.is_some() as u8 + 1);
        self.last_def = None;
        self.adopt_pins(self.asm, sig, None);
        match ret {
            Some(Kind::Val) => {
                let rt = self.struct_of_sig(&sig.ret.clone())?;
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

    /// `newobj` of a struct constructor: a zeroed temporary becomes `this` of the call and the
    /// result. `Ok(false)` for any other type (a class: P1-1).
    fn newobj_struct(&mut self, t: Token) -> Result<bool> {
        let target = self.rt.ts.resolve_callee_in(self.asm, t, &self.g.args)?;
        let CallTarget::Method(m) = target else { return Ok(false) };
        let (owner, sig) = {
            let md = self.rt.ts.method(m);
            (md.owner, md.sig().clone())
        };
        if self.rt.ts.ty(owner).kind != TypeKind::Struct {
            return Ok(false);
        }
        let n = sig.params.len();
        let mut args = Vec::with_capacity(n);
        for _ in 0..n {
            args.push(self.pop()?.1);
        }
        args.reverse();
        let func = self.rt.method_value(m);
        let dynamic = self.dynamic_callee(m, t);
        self.max_window = self.max_window.max(n + 2);
        let w = self.reg(self.w)?;
        let this = self.reg(self.w + 1)?;
        for (j, r) in args.iter().enumerate() {
            let slot = self.reg(self.w + 2 + j)?;
            self.b.abc(Op::Move, slot, *r, 0);
        }
        let dst = self.push_temp(owner)?;
        self.ext2(extops::ZERO, dst, 0, 0, owner.0);
        self.b.abc(Op::Move, this, dst, 0);
        let end = self.w + n + 2;
        let ctor_args: Vec<_> = (this..end as u8).collect();
        if dynamic.is_some() || !self.inline_ctor(m, &func, &ctor_args, end) {
            match dynamic {
                Some(idx) => self.emit_lookup(w, idx),
                None => self.load_const(w, Const::Method(m), func),
            }
            self.b.abc(Op::Call, w, (n + 2) as u8, 1);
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
