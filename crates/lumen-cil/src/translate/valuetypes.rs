//! Value types and pointers in the translator (P1-2): struct locals, arguments and returns,
//! address-taking ops, `ldind` / `stind` / `ldobj` / `stobj`, `initobj`, `sizeof`, `localloc`,
//! function pointers. The run-time model is in `crate::valuetypes`.
//!
//! Where a local or argument lives (`Store`):
//!
//! - a plain register, for everything whose address is never taken;
//! - a struct: its register holds the struct's own object for the whole call, stores copy into
//!   it (`COPYINTO`), so a pointer to it (the object) stays valid; an argument the callee can
//!   modify is cloned when the call starts;
//! - an address-taken blittable scalar: a block of unmanaged memory owned by the register, so its
//!   address is both a managed and an unmanaged pointer;
//! - an address-taken reference or pointer: a cell, addressed by a `Ref`.

use cildec::{Instruction, OpCode, Operand, TableId, Token};

use super::*;
use crate::extops::{ind, ptr, raw};
use crate::layout::Loc;
use crate::types::{TypeId, TypeKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Store {
    Reg,
    /// A struct argument that the callee modifies: cloned at entry.
    Own,
    Cell,
    Raw { size: u32, ind: u32 },
    RawStruct { size: u32, ty: TypeId },
}

pub(super) struct Scan {
    pub addr_locals: Vec<bool>,
    pub addr_args: Vec<bool>,
    pub conv_locals: Vec<bool>,
    pub conv_args: Vec<bool>,
    pub mutated_args: Vec<bool>,
    pub localloc: usize,
}

pub(super) fn scan(body: &IlBody, nargs: usize) -> Scan {
    let nlocals = body.locals.len();
    let mut s = Scan {
        addr_locals: vec![false; nlocals],
        addr_args: vec![false; nargs],
        conv_locals: vec![false; nlocals],
        conv_args: vec![false; nargs],
        mutated_args: vec![false; nargs],
        localloc: 0,
    };
    for (i, f) in body.insns.iter().enumerate() {
        let ins = &f.instruction;
        let var = match ins.operand {
            Operand::Var(v) => v as usize,
            _ => usize::MAX,
        };
        let converted = || {
            body.insns.get(i + 1).is_some_and(|n| {
                matches!(n.instruction.opcode, OpCode::ConvU | OpCode::ConvI | OpCode::ConvOvfU | OpCode::ConvOvfI | OpCode::ConvOvfUUn | OpCode::ConvOvfIUn)
            })
        };
        match ins.opcode {
            OpCode::Ldloca | OpCode::LdlocaS if var < nlocals => {
                s.addr_locals[var] = true;
                s.conv_locals[var] |= converted();
            }
            OpCode::Ldarga | OpCode::LdargaS if var < nargs => {
                s.addr_args[var] = true;
                s.conv_args[var] |= converted();
            }
            OpCode::Starg | OpCode::StargS if var < nargs => s.mutated_args[var] = true,
            OpCode::Localloc => s.localloc += 1,
            _ => {}
        }
    }
    s
}

fn kind_of_ind(k: u32) -> Kind {
    match k {
        ind::I8 => Kind::I8,
        ind::R4 => Kind::R4,
        ind::R8 => Kind::R8,
        ind::I => Kind::NI,
        ind::REF => Kind::Ref,
        _ => Kind::I4,
    }
}

impl Translator<'_> {
    /// The struct type a signature type names, when it is a (non-primitive) struct.
    pub(super) fn struct_type(&mut self, t: &SigType) -> Option<TypeId> {
        match t {
            SigType::ValueType(tok) => self.rt.ts.struct_of(self.asm, *tok),
            _ => None,
        }
    }

    pub(super) fn classify_storage(&mut self, sc: &Scan) -> Vec<Store> {
        let mut stores = Vec::with_capacity(self.nargs + self.locals.len());
        for a in 0..self.nargs {
            let kind = self.arg_kinds[a];
            let ty = self.arg_sig(a);
            stores.push(self.classify_one(kind, ty.as_ref(), sc.addr_args[a], sc.conv_args[a], sc.mutated_args[a] || sc.addr_args[a]));
        }
        for l in 0..self.locals.len() {
            let (kind, ty) = (self.local_kinds[l], self.locals[l].clone());
            stores.push(self.classify_one(kind, Some(&ty), sc.addr_locals[l], sc.conv_locals[l], false));
        }
        stores
    }

    fn arg_sig(&self, a: usize) -> Option<SigType> {
        let md = self.rt.ts.method(self.mid);
        let this = md.sig.has_this as usize;
        a.checked_sub(this).and_then(|p| md.sig.params.get(p).cloned())
    }

    fn classify_one(&mut self, kind: Kind, ty: Option<&SigType>, addr: bool, conv: bool, modified: bool) -> Store {
        let Some(ty) = ty else { return if addr { Store::Cell } else { Store::Reg } };
        if kind == Kind::Val {
            let Ok(shape) = self.rt.ts.shape_of(self.asm, ty) else { return if modified { Store::Own } else { Store::Reg } };
            if conv && shape.blittable {
                if let Loc::Struct(t) = shape.loc {
                    return Store::RawStruct { size: shape.size, ty: t };
                }
            }
            return if modified { Store::Own } else { Store::Reg };
        }
        if !addr {
            return Store::Reg;
        }
        match self.rt.ts.shape_of(self.asm, ty) {
            Ok(s) if s.blittable => match s.loc {
                Loc::Scalar(k) => Store::Raw { size: s.size, ind: k },
                _ => Store::Cell,
            },
            _ => Store::Cell,
        }
    }

    fn store_of(&self, reg: usize) -> Store {
        self.stores[reg]
    }

    /// Argument `a` gets its storage; locals get their zero values.
    pub(super) fn prologue_storage(&mut self) -> Result<()> {
        for l in 0..self.locals.len() {
            let r = self.local_reg(l)?;
            match self.store_of(self.nargs + l) {
                Store::Cell => {
                    self.b.abc(Op::NewCell, r, r, 0);
                }
                Store::Raw { size, .. } | Store::RawStruct { size, .. } => {
                    self.ext2(extops::RAW, r, 0, 0, raw::NEW | size << 8);
                }
                _ => {
                    if self.local_kinds[l] == Kind::Val {
                        let ty = self.locals[l].clone();
                        let t = self.struct_type(&ty).ok_or("a local of a value type that is not a struct")?;
                        self.ext2(extops::ZERO, r, 0, 0, t.0);
                    }
                }
            }
        }
        let (t0, t1) = (self.slot(0)?, self.slot(1)?);
        for a in 0..self.nargs {
            let r = self.arg_reg(a)?;
            match self.store_of(a) {
                Store::Own => {
                    self.ext2(extops::COPYVAL, r, r, 0, 0);
                }
                Store::Cell => {
                    self.b.abc(Op::NewCell, r, r, 0);
                }
                Store::Raw { size, ind } => {
                    self.ext2(extops::RAW, t0, 0, 0, raw::NEW | size << 8);
                    self.ext2(extops::RAW, t1, t0, 0, raw::ADDR);
                    self.ext2(extops::STIND, t1, r, 0, ind);
                    self.b.abc(Op::Move, r, t0, 0);
                }
                Store::RawStruct { size, ty } => {
                    self.ext2(extops::RAW, t0, 0, 0, raw::NEW | size << 8);
                    self.ext2(extops::RAW, t1, t0, 0, raw::ADDR);
                    self.ext2(extops::STOBJ, t1, r, 0, ty.0);
                    self.b.abc(Op::Move, r, t0, 0);
                }
                Store::Reg => {}
            }
        }
        self.last_def = None;
        Ok(())
    }

    // ---- loads and stores of locals and arguments --------------------------------------------

    fn load_var(&mut self, idx: usize, reg: u8, kind: Kind) -> Result<()> {
        match self.store_of(idx) {
            Store::Reg | Store::Own => self.push_alias(kind, reg),
            Store::Cell => {
                let dst = self.push_slot(kind)?;
                self.abc(Op::GetCell, dst, reg, 0);
            }
            Store::Raw { ind, .. } => {
                let dst = self.push_slot(kind)?;
                self.ext2(extops::RAW, dst, reg, 0, raw::ADDR);
                self.ext2(extops::LDIND, dst, dst, 0, ind);
            }
            Store::RawStruct { ty, .. } => {
                let dst = self.push_slot(Kind::Val)?;
                self.ext2(extops::RAW, dst, reg, 0, raw::ADDR);
                self.ext2(extops::LDOBJ, dst, dst, 0, ty.0);
            }
        }
        Ok(())
    }

    pub(super) fn ldloc(&mut self, l: usize) -> Result<()> {
        let kind = *self.local_kinds.get(l).ok_or("ldloc out of range")?;
        let r = self.local_reg(l)?;
        self.load_var(self.nargs + l, r, kind)
    }

    pub(super) fn ldarg(&mut self, a: usize) -> Result<()> {
        let kind = *self.arg_kinds.get(a).ok_or("ldarg out of range")?;
        let r = self.arg_reg(a)?;
        self.load_var(a, r, kind)
    }

    fn store_var(&mut self, idx: usize, reg: u8, kind: Kind, at: usize) -> Result<()> {
        match self.store_of(idx) {
            Store::Reg | Store::Own if kind != Kind::Val => self.store_to(reg, at),
            Store::Reg | Store::Own => {
                let (_e, src) = self.pop()?;
                self.spill_aliases_of(reg)?;
                self.ext2(extops::COPYINTO, reg, src, 0, 0);
                self.last_def = None;
                Ok(())
            }
            Store::Cell => {
                let (_e, src) = self.pop()?;
                self.b.abc(Op::SetCell, reg, src, 0);
                self.last_def = None;
                Ok(())
            }
            Store::Raw { ind, .. } => {
                let (_e, src) = self.pop()?;
                let t = self.slot(self.stack.len() + 1)?;
                self.ext2(extops::RAW, t, reg, 0, raw::ADDR);
                self.ext2(extops::STIND, t, src, 0, ind);
                self.last_def = None;
                Ok(())
            }
            Store::RawStruct { ty, .. } => {
                let (_e, src) = self.pop()?;
                let t = self.slot(self.stack.len() + 1)?;
                self.ext2(extops::RAW, t, reg, 0, raw::ADDR);
                self.ext2(extops::STOBJ, t, src, 0, ty.0);
                self.last_def = None;
                Ok(())
            }
        }
    }

    pub(super) fn stloc(&mut self, l: usize, at: usize) -> Result<()> {
        let kind = *self.local_kinds.get(l).ok_or("stloc out of range")?;
        let r = self.local_reg(l)?;
        self.store_var(self.nargs + l, r, kind, at)
    }

    pub(super) fn starg(&mut self, a: usize, at: usize) -> Result<()> {
        let kind = *self.arg_kinds.get(a).ok_or("starg out of range")?;
        let r = self.arg_reg(a)?;
        self.store_var(a, r, kind, at)
    }

    fn address_of_var(&mut self, idx: usize, reg: u8) -> Result<()> {
        match self.store_of(idx) {
            Store::Reg | Store::Own => {
                self.push_alias(Kind::Ptr, reg);
            }
            Store::Cell => {
                let dst = self.push_slot(Kind::Ptr)?;
                self.ext2(extops::PTROP, dst, reg, 0, ptr::CELL);
            }
            Store::Raw { .. } | Store::RawStruct { .. } => {
                let dst = self.push_slot(Kind::Ptr)?;
                self.ext2(extops::RAW, dst, reg, 0, raw::ADDR);
            }
        }
        Ok(())
    }

    pub(super) fn ldloca(&mut self, l: usize) -> Result<()> {
        if l >= self.locals.len() {
            return Err("ldloca out of range".into());
        }
        let r = self.local_reg(l)?;
        self.address_of_var(self.nargs + l, r)
    }

    pub(super) fn ldarga(&mut self, a: usize) -> Result<()> {
        if a >= self.nargs {
            return Err("ldarga out of range".into());
        }
        let r = self.arg_reg(a)?;
        self.address_of_var(a, r)
    }

    // ---- types and fields --------------------------------------------------------------------

    /// Memory shape of the type a `ldobj` / `sizeof` / `initobj` style token names.
    fn type_shape(&mut self, tok: Token) -> Result<crate::layout::Shape> {
        let sig = match tok.table() {
            Some(TableId::TypeSpec) => {
                let a = self.rt.ts.universe.get(self.asm).clone();
                a.type_spec_sig(tok.rid())?
            }
            _ => {
                let d = self.rt.ts.universe.resolve_type(self.asm, tok).ok_or("cannot resolve a type token")?;
                let t = self.rt.ts.type_from_def(d)?;
                match self.rt.ts.ty(t).kind {
                    TypeKind::Struct | TypeKind::Enum => SigType::ValueType(tok),
                    _ => SigType::Class(tok),
                }
            }
        };
        self.rt.ts.shape_of(self.asm, &sig)
    }

    fn field_of(&mut self, tok: Token) -> Result<FieldId> {
        match tok.table() {
            Some(TableId::Field) => self.rt.ts.field_from_def(self.asm, tok.rid()),
            Some(TableId::MemberRef) => {
                let a = self.rt.ts.universe.get(self.asm).clone();
                let info = a.member_ref(tok.rid())?;
                let d = self.rt.ts.universe.resolve_type(self.asm, info.parent).ok_or("cannot resolve the type of a field reference")?;
                let t = self.rt.ts.type_from_def(d)?;
                let found = self.rt.ts.ty(t).fields.iter().copied().find(|&f| *self.rt.ts.field(f).name == *info.name);
                found.ok_or_else(|| format!("field not found: {}", info.name))
            }
            _ => Err("unsupported field token".into()),
        }
    }

    fn field_is_primitive_owner(&mut self, f: FieldId) -> Option<SigType> {
        let owner = self.rt.ts.field(f).owner;
        self.rt.ts.primitive_of_name(owner)
    }

    // ---- instructions ------------------------------------------------------------------------

    fn ldind(&mut self, kind: u32) -> Result<()> {
        let (_e, p) = self.pop()?;
        let dst = self.push_slot(kind_of_ind(kind))?;
        self.ext2(extops::LDIND, dst, p, 0, kind);
        Ok(())
    }

    fn stind(&mut self, kind: u32) -> Result<()> {
        let (_ev, v) = self.pop()?;
        let (_ep, p) = self.pop()?;
        self.ext2(extops::STIND, p, v, 0, kind);
        self.last_def = None;
        Ok(())
    }

    fn pop_pointer_pair(&mut self) -> Result<(u8, u8)> {
        let (_ev, v) = self.pop()?;
        let (_ep, p) = self.pop()?;
        Ok((p, v))
    }

    /// Handles the opcodes of this area; `false` when `ins` is not one of them.
    pub(super) fn value_insn(&mut self, _i: usize, ins: &Instruction) -> Result<bool> {
        use OpCode::*;
        match ins.opcode {
            Ldloca | LdlocaS => {
                let Operand::Var(v) = ins.operand else { return Err("missing variable operand".into()) };
                self.ldloca(v as usize)?
            }
            Ldarga | LdargaS => {
                let Operand::Var(v) = ins.operand else { return Err("missing variable operand".into()) };
                self.ldarga(v as usize)?
            }
            LdindI1 => self.ldind(ind::I1)?,
            LdindU1 => self.ldind(ind::U1)?,
            LdindI2 => self.ldind(ind::I2)?,
            LdindU2 => self.ldind(ind::U2)?,
            LdindI4 => self.ldind(ind::I4)?,
            LdindU4 => self.ldind(ind::U4)?,
            LdindI8 => self.ldind(ind::I8)?,
            LdindR4 => self.ldind(ind::R4)?,
            LdindR8 => self.ldind(ind::R8)?,
            LdindI => self.ldind(ind::I)?,
            LdindRef => self.ldind(ind::REF)?,
            StindI1 => self.stind(ind::I1)?,
            StindI2 => self.stind(ind::I2)?,
            StindI4 => self.stind(ind::I4)?,
            StindI8 => self.stind(ind::I8)?,
            StindR4 => self.stind(ind::R4)?,
            StindR8 => self.stind(ind::R8)?,
            StindI => self.stind(ind::I)?,
            StindRef => self.stind(ind::REF)?,
            Ldobj => {
                let Operand::Type(tok) = ins.operand else { return Err("bad ldobj operand".into()) };
                let shape = self.type_shape(tok)?;
                match shape.loc {
                    Loc::Struct(t) => {
                        let (_e, p) = self.pop()?;
                        let dst = self.push_slot(Kind::Val)?;
                        self.ext2(extops::LDOBJ, dst, p, 0, t.0);
                    }
                    Loc::Scalar(k) => self.ldind(k)?,
                    Loc::Ref => self.ldind(ind::REF)?,
                }
            }
            Stobj => {
                let Operand::Type(tok) = ins.operand else { return Err("bad stobj operand".into()) };
                let shape = self.type_shape(tok)?;
                match shape.loc {
                    Loc::Struct(t) => {
                        let (p, v) = self.pop_pointer_pair()?;
                        self.ext2(extops::STOBJ, p, v, 0, t.0);
                        self.last_def = None;
                    }
                    Loc::Scalar(k) => self.stind(k)?,
                    Loc::Ref => self.stind(ind::REF)?,
                }
            }
            Cpobj => {
                let Operand::Type(tok) = ins.operand else { return Err("bad cpobj operand".into()) };
                let shape = self.type_shape(tok)?;
                let (dst, src) = self.pop_pointer_pair()?;
                match shape.loc {
                    Loc::Struct(t) => self.ext2(extops::CPOBJ, dst, src, 0, t.0),
                    Loc::Scalar(k) => {
                        let tmp = self.slot(self.stack.len() + 2)?;
                        self.ext2(extops::LDIND, tmp, src, 0, k);
                        self.ext2(extops::STIND, dst, tmp, 0, k);
                    }
                    Loc::Ref => {
                        let tmp = self.slot(self.stack.len() + 2)?;
                        self.ext2(extops::LDIND, tmp, src, 0, ind::REF);
                        self.ext2(extops::STIND, dst, tmp, 0, ind::REF);
                    }
                }
                self.last_def = None;
            }
            Initobj => {
                let Operand::Type(tok) = ins.operand else { return Err("bad initobj operand".into()) };
                let shape = self.type_shape(tok)?;
                let (_e, p) = self.pop()?;
                let aux = match shape.loc {
                    Loc::Struct(t) => t.0,
                    _ => u32::MAX,
                };
                self.ext2(extops::INITOBJ, p, 0, 0, aux);
                self.last_def = None;
            }
            Sizeof => {
                let Operand::Type(tok) = ins.operand else { return Err("bad sizeof operand".into()) };
                let size = self.type_shape(tok)?.size as i32;
                let r = self.push_slot(Kind::I4)?;
                self.load_const(r, format!("i4:{size}"), Value::i4(size));
            }
            Localloc => {
                let (_e, n) = self.pop()?;
                let anchor = self.localloc_anchor()?;
                let dst = self.push_slot(Kind::NI)?;
                self.ext2(extops::RAW, dst, n, anchor, raw::ALLOC);
            }
            Ldfld => {
                let Operand::Field(tok) = ins.operand else { return Err("bad ldfld operand".into()) };
                let f = self.field_of(tok)?;
                if f_is_static(self, f) {
                    return Err("ldfld of a static field".into());
                }
                let (fasm, fty) = {
                    let fd = self.rt.ts.field(f);
                    (fd.asm, fd.ty.clone())
                };
                let kind = kind_of(self.rt, fasm, &fty)?;
                let (e, b) = self.pop()?;
                if let Some(p) = self.field_is_primitive_owner(f) {
                    if matches!(e.kind, Kind::Ptr) {
                        let k = self.rt.ts.shape_of(fasm, &p).map(|s| if let Loc::Scalar(k) = s.loc { k } else { ind::I4 })?;
                        let dst = self.push_slot(kind)?;
                        self.ext2(extops::LDIND, dst, b, 0, k);
                    } else {
                        let dst = self.push_slot(kind)?;
                        self.mov(dst, b);
                    }
                } else {
                    let dst = self.push_slot(kind)?;
                    self.ext2(extops::LDFLDV, dst, b, 0, f.0);
                }
            }
            Ldflda => {
                let Operand::Field(tok) = ins.operand else { return Err("bad ldflda operand".into()) };
                let f = self.field_of(tok)?;
                let (_e, b) = self.pop()?;
                let dst = self.push_slot(Kind::Ptr)?;
                if self.field_is_primitive_owner(f).is_some() {
                    self.mov(dst, b);
                } else {
                    self.ext2(extops::LDFLDA, dst, b, 0, f.0);
                }
            }
            Stfld => {
                let Operand::Field(tok) = ins.operand else { return Err("bad stfld operand".into()) };
                let f = self.field_of(tok)?;
                let (ev, v) = self.pop()?;
                let (_eb, b) = self.pop()?;
                if let Some(p) = self.field_is_primitive_owner(f) {
                    let fasm = self.rt.ts.field(f).asm;
                    let k = self.rt.ts.shape_of(fasm, &p).map(|s| if let Loc::Scalar(k) = s.loc { k } else { ind::I4 })?;
                    self.ext2(extops::STIND, b, v, 0, k);
                } else {
                    self.ext2(extops::STFLDV, b, v, (ev.kind == Kind::Val) as u8, f.0);
                }
                self.last_def = None;
            }
            Ldsflda => {
                let Operand::Field(tok) = ins.operand else { return Err("bad ldsflda operand".into()) };
                let f = self.field_of(tok)?;
                let (fasm, frid) = {
                    let fd = self.rt.ts.field(f);
                    (fd.asm, fd.rid)
                };
                let data = self.rt.ts.universe.get(fasm).field_data(frid);
                let dst = self.push_slot(Kind::Ptr)?;
                match data {
                    Some(d) => {
                        let addr = d.as_ptr() as i64;
                        self.load_const(dst, format!("rva:{addr}"), Value::NInt(addr));
                    }
                    None => self.ext2(extops::LDSFLDA, dst, 0, 0, f.0),
                }
            }
            Calli => {
                let Operand::Sig(t) = ins.operand else { return Err("bad calli operand".into()) };
                let a = self.rt.ts.universe.get(self.asm).clone();
                let sig = a.standalone_sig(t)?;
                self.calli(&sig)?
            }
            Unbox => {
                let Operand::Type(tok) = ins.operand else { return Err("bad unbox operand".into()) };
                if !matches!(self.type_shape(tok)?.loc, Loc::Struct(_)) {
                    return Ok(false);
                }
                let (_e, b) = self.pop()?;
                let dst = self.push_slot(Kind::Ptr)?;
                self.mov(dst, b);
            }
            Box | UnboxAny => {
                let Operand::Type(tok) = ins.operand else { return Err("bad box operand".into()) };
                if !matches!(self.type_shape(tok)?.loc, Loc::Struct(_)) {
                    return Ok(false);
                }
                let boxing = ins.opcode == Box;
                let (_e, b) = self.pop()?;
                let dst = self.push_slot(if boxing { Kind::Ref } else { Kind::Val })?;
                self.ext2(extops::COPYVAL, dst, b, 0, 0);
            }
            Newobj => {
                let Operand::Method(t) = ins.operand else { return Err("bad newobj operand".into()) };
                return self.newobj_struct(t);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Registers a suspended async body must not keep: pointers and ref-struct locals.
    pub(super) fn ref_like_locals(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.async_body {
            return out;
        }
        for l in 0..self.locals.len() {
            let ty = self.locals[l].clone();
            let by_ref = match self.struct_type(&ty) {
                Some(t) => self.rt.ts.instance_fields(t).iter().any(|(_, f)| matches!(f, SigType::ByRef(_))),
                None => matches!(ty, SigType::Ptr(_)),
            };
            if by_ref {
                if let Ok(r) = self.local_reg(l) {
                    out.push(r);
                }
            }
        }
        out
    }

    fn localloc_anchor(&mut self) -> Result<u8> {
        let k = self.next_anchor;
        self.next_anchor += 1;
        self.reg(self.nargs + self.locals.len() + k)
    }

    fn calli(&mut self, sig: &crate::metadata::MethodSignature) -> Result<()> {
        let n = sig.arg_count();
        let (_f, rf) = self.pop()?;
        let rf = {
            let t = self.slot(self.stack.len() + n + 1)?;
            self.ext2(extops::PTROP, t, rf, 0, ptr::FUNC);
            t
        };
        let ret = if sig.returns_value() { Some(kind_of(self.rt, self.asm, &sig.ret)?) } else { None };
        let mut args = Vec::with_capacity(n);
        for _ in 0..n {
            args.push(self.pop()?.1);
        }
        args.reverse();
        self.max_window = self.max_window.max(n + 1);
        let w = self.reg(self.w)?;
        self.b.abc(Op::Move, w, rf, 0);
        for (j, r) in args.iter().enumerate() {
            let dst = self.reg(self.w + 1 + j)?;
            self.b.abc(Op::Move, dst, *r, 0);
        }
        self.b.abc(Op::Call, w, (n + 1) as u8, ret.is_some() as u8 + 1);
        self.last_def = None;
        if let Some(k) = ret {
            let dst = self.push_slot(k)?;
            self.mov(dst, w);
        }
        Ok(())
    }

    /// `newobj` of a struct constructor: a zeroed instance becomes `this` of the call and the
    /// result. `Ok(false)` for any other type (a class: P1-1).
    fn newobj_struct(&mut self, t: Token) -> Result<bool> {
        let target = self.rt.ts.resolve_callee(self.asm, t)?;
        let CallTarget::Method(m) = target else { return Ok(false) };
        let (owner, sig) = {
            let md = self.rt.ts.method(m);
            (md.owner, md.sig.clone())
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
        self.max_window = self.max_window.max(n + 2);
        let w = self.reg(self.w)?;
        let this = self.reg(self.w + 1)?;
        for (j, r) in args.iter().enumerate() {
            let dst = self.reg(self.w + 2 + j)?;
            self.b.abc(Op::Move, dst, *r, 0);
        }
        let dst = self.push_slot(Kind::Val)?;
        self.load_const(w, format!("fn:{}", m.0), func);
        self.ext2(extops::ZERO, dst, 0, 0, owner.0);
        self.b.abc(Op::Move, this, dst, 0);
        self.b.abc(Op::Call, w, (n + 2) as u8, 1);
        self.last_def = None;
        Ok(true)
    }
}

fn f_is_static(t: &Translator<'_>, f: FieldId) -> bool {
    t.rt.ts.field(f).is_static()
}
