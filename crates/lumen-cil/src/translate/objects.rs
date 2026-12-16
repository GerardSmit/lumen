//! Object-model instructions of the translator (P1-1): calls (direct, virtual, interface and
//! `newobj`), instance and static fields, casts, arrays, boxing and the `ldtoken` folds.
//!
//! A virtual call is `LDVIRT` into the call window's callee slot followed by an ordinary `Call`:
//! the op looks up the method on the receiver (already copied into the window) and leaves the
//! function value where `Call` expects it.

use std::rc::Rc;

use super::*;
use crate::generics::LookupKind;
use crate::metadata::MethodSignature;
use crate::objects::field_aux;
use crate::types::{ArrayOp, Prim, Store, TypeId, TypeKind};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CallMode {
    Call,
    Callvirt,
    Newobj,
}

pub(super) fn kind_of_store(s: Store) -> Option<Kind> {
    Some(match s {
        Store::I1 | Store::U1 | Store::I2 | Store::U2 | Store::I4 => Kind::I4,
        Store::I8 => Kind::I8,
        Store::R4 => Kind::R4,
        Store::R8 => Kind::R8,
        Store::NInt => Kind::NI,
        Store::Ptr => Kind::Ptr,
        Store::Ref => Kind::Ref,
        Store::Struct => return None,
    })
}

impl Translator<'_> {
    fn type_arg(&mut self, tok: cildec::Token) -> Result<TypeId> {
        self.type_operand(tok)
    }

    fn store_kind_or_struct(&mut self, t: TypeId) -> Result<(Store, Option<Kind>)> {
        let s = self.rt.ts.store_of_type(t)?;
        Ok((s, kind_of_store(s)))
    }

    fn is_ref_type(&self, t: TypeId) -> bool {
        !self.rt.ts.is_value_type(t)
    }

    /// Storage kind and stack kind of a value of type `t` in a field or element.
    fn store_kind(&mut self, t: TypeId) -> Result<(Store, Kind)> {
        let s = self.rt.ts.store_of_type(t)?;
        let k = kind_of_store(s).ok_or_else(|| format!("value types are not supported yet (P1-2): {}", self.rt.ts.ty(t).name))?;
        Ok((s, k))
    }

    // ---- calls -------------------------------------------------------------------------------

    /// IL jmp forwards the current argument values, including starg changes.
    /// Only transfer independent values. Pointers into the departing frame,
    /// generic contexts and pending exception handlers require separate care.
    pub(super) fn jmp_method(&mut self, token: cildec::Token) -> Result<()> {
        let CallTarget::Method(target) = self.rt.ts.resolve_callee_in(self.asm, token, &self.g.args)? else {
            return Err("jmp requires a managed method".into());
        };
        let from = self.rt.ts.method(self.mid);
        let to = self.rt.ts.method(target);
        if !self.stack.is_empty() || !self.eh.regions.is_empty() || self.filter.is_some()
            || self.async_body || !self.g.args.is_empty() || self.rt.ts.method_inst(target).is_some()
            || from.asm != to.asm || from.sig() != to.sig() || (from.sig().has_this && from.owner != to.owner)
            || self.arg_kinds.iter().any(|k| matches!(k, Kind::Val | Kind::Ptr))
            || matches!(self.ret_kind, Some(Kind::Val | Kind::Ptr))
        {
            return Err("jmp requires a compatible, self-contained argument list".into());
        }
        let w = self.reg(self.w)?;
        self.max_window = self.max_window.max(self.nargs + 1);
        let f = self.rt.method_value(target);
        self.load_const(w, Const::Method(target), f);
        for i in 0..self.nargs {
            self.ldarg(i)?;
            let (_, src) = self.pop()?;
            self.mov(self.reg(self.w + 1 + i)?, src);
        }
        self.frame_end();
        self.b.abc(Op::TailCall, w, (self.nargs + 1) as u8, 0);
        self.reachable = false;
        Ok(())
    }

    pub(super) fn call_site(&mut self, token: cildec::Token, mode: CallMode) -> Result<()> {
        let target = self.rt.ts.resolve_callee_in(self.asm, token, &self.g.args)?;
        let dynamic = match &target {
            CallTarget::Method(m) => self.dynamic_callee(*m, token),
            _ => None,
        };
        if dynamic.is_some() && mode != CallMode::Call {
            return Err(format!("virtual call or allocation on a shared instantiation: {NEEDS_EXACT}"));
        }
        self.call_target(target, dynamic, mode)
    }

    /// A call of a resolved callee; `dynamic` is the lookup that yields it when it depends on a
    /// shared parameter.
    pub(super) fn call_target(&mut self, target: CallTarget, dynamic: Option<u32>, mode: CallMode) -> Result<()> {
        if let CallTarget::Method(m) = &target {
            if mode != CallMode::Newobj && self.try_intrinsic(*m)? {
                return Ok(());
            }
        }
        if mode != CallMode::Newobj && self.exact_type_test()? {
            return Ok(());
        }
        let (sig, sig_asm, mut func, mut method): (Rc<MethodSignature>, AsmId, Option<(Const, Value)>, Option<MethodId>) = match target {
            CallTarget::ArrayMethod { array, op, sig } => return self.array_method(array, op, &sig, mode),
            CallTarget::Method(m) => {
                let md = self.rt.ts.method(m);
                let (sig, asm) = (md.sig().clone(), md.asm);
                (sig, asm, Some((Const::Method(m), self.rt.method_value(m))), Some(m))
            }
            CallTarget::Icall { key, sig } => {
                let v = self.rt.icall_value(&key).ok_or_else(|| format!("missing internal call {key}"))?;
                (sig, self.asm, Some((Const::Icall(key.into()), v)), None)
            }
        };
        let newobj = mode == CallMode::Newobj;
        let argc = if newobj { sig.params.len() } else { sig.arg_count() };
        let ret = if newobj {
            Some(Kind::Ref)
        } else if sig.returns_value() {
            Some(kind_of(self.rt, sig_asm, &sig.ret)?)
        } else {
            None
        };
        let mut args = Vec::with_capacity(argc);
        for _ in 0..argc {
            args.push(self.pop()?.1);
        }
        args.reverse();
        self.max_window = self.max_window.max(argc + 3);
        let w = self.reg(self.w)?;

        if newobj {
            return self.newobj(w, &args, method, &func, &sig);
        }

        let mut direct = false;
        if mode == CallMode::Callvirt && sig.has_this {
            if let Some(ct) = self.constrained.take() {
                if let Some(target) = self.constrained_this(ct, method, &mut args[0])? {
                    method = Some(target);
                    func = Some((Const::Method(target), self.rt.method_value(target)));
                    direct = true;
                }
            }
        }
        let gvm = method.filter(|&m| mode == CallMode::Callvirt && self.rt.ts.method_inst(m).is_some_and(|mi| !mi.args.method.is_empty()));
        let virt = !direct && mode == CallMode::Callvirt && sig.has_this && method.is_some_and(|m| self.rt.ts.method(m).is_virtual());
        if mode == CallMode::Callvirt && sig.has_this && !virt {
            self.b.ext(extops::NULLCHK, args[0], 0, 0);
            self.last_def = None;
        }
        let (key, f) = func.expect("a call target");
        if !self.in_candidate && !virt && !direct && dynamic.is_none() {
            if let Some(m) = method {
                let inlined = match ret {
                    Some(kind) => self.inline_value(m, &f, &args, kind),
                    None => self.inline_ctor(m, &f, &args, self.w),
                };
                if inlined {
                    return Ok(());
                }
            }
        }
        if let (true, Some(m)) = (virt, gvm) {
            for (j, r) in args.iter().enumerate() {
                let dst = self.reg(self.w + 1 + j)?;
                self.b.abc(Op::Move, dst, *r, 0);
            }
            let this = self.reg(self.w + 1)?;
            self.b.ext(crate::generics::GVMTARGET, w, this, 0);
            self.b.aux(m.0);
        } else if virt {
            let m = method.expect("a virtual method");
            self.rt.ts.ensure_dispatch(self.rt.ts.method(m).owner)?;
            for (j, r) in args.iter().enumerate() {
                let dst = self.reg(self.w + 1 + j)?;
                self.b.abc(Op::Move, dst, *r, 0);
            }
            let this = self.reg(self.w + 1)?;
            self.b.ext(extops::LDVIRT, w, this, 0);
            self.b.aux(m.0);
        } else {
            match dynamic {
                Some(idx) => self.emit_lookup(w, idx),
                None => self.load_const(w, key, f),
            }
            for (j, r) in args.iter().enumerate() {
                let dst = self.reg(self.w + 1 + j)?;
                self.b.abc(Op::Move, dst, *r, 0);
            }
        }
        self.b.abc(Op::Call, w, (argc + 1) as u8, ret.is_some() as u8 + 1);
        self.last_def = None;
        let owner = method.map(|m| self.rt.ts.method(m).owner);
        self.adopt_pins(sig_asm, &sig, owner);
        match ret {
            Some(Kind::Val) => {
                let t = self.struct_type_of(sig_asm, &sig.ret.clone())?;
                self.take_result(t)?;
            }
            Some(k) => {
                let dst = self.push_slot(k)?;
                self.mov(dst, w);
            }
            None => {}
        }
        Ok(())
    }

    fn newobj(&mut self, w: u8, args: &[u8], method: Option<MethodId>, func: &Option<(Const, Value)>, sig: &MethodSignature) -> Result<()> {
        let (key, f) = func.clone().expect("a constructor");
        let owner = match method {
            Some(m) => Some(self.rt.ts.method(m).owner),
            None => None,
        };
        let is_string = match owner {
            Some(t) => &*self.rt.ts.ty(t).name == "System.String",
            None => matches!(&key, Const::Icall(k) if k.starts_with("System.String::")),
        };
        if is_string {
            self.load_const(w, key, f);
            for (j, r) in args.iter().enumerate() {
                let dst = self.reg(self.w + 1 + j)?;
                self.b.abc(Op::Move, dst, *r, 0);
            }
            self.b.abc(Op::Call, w, (args.len() + 1) as u8, 2);
            self.last_def = None;
            let dst = self.push_slot(Kind::Ref)?;
            self.mov(dst, w);
            return Ok(());
        }
        let t = owner.ok_or("newobj of a type without a definition")?;
        match self.rt.ts.ty(t).kind {
            TypeKind::Delegate => return Err("delegates are not supported yet (P1-5)".into()),
            TypeKind::Struct | TypeKind::Enum => return Err("newobj of a value type needs the value-type support (P1-2)".into()),
            _ => {}
        }
        self.rt.ts.ensure_layout(t)?;
        let _ = sig;
        let objr = self.reg(self.w + 1)?;
        self.ext2(extops::NEWOBJ, objr, 0, 0, t.0);
        for (j, r) in args.iter().enumerate() {
            let dst = self.reg(self.w + 2 + j)?;
            self.b.abc(Op::Move, dst, *r, 0);
        }
        let dst = self.push_slot(Kind::Ref)?;
        self.b.abc(Op::Move, dst, objr, 0);
        self.load_const(w, key, f);
        self.b.abc(Op::Call, w, (args.len() + 2) as u8, 1);
        self.last_def = None;
        Ok(())
    }

    fn array_method(&mut self, array: TypeId, op: ArrayOp, sig: &MethodSignature, mode: CallMode) -> Result<()> {
        let (rank, elem) = match self.rt.ts.ty(array).kind {
            TypeKind::Array { rank } => (rank as usize, self.rt.ts.ty(array).element),
            TypeKind::SzArray => (1, self.rt.ts.ty(array).element),
            _ => return Err("array method on a non-array type".into()),
        };
        let elem = elem.ok_or("array type without an element type")?;
        let argc = if mode == CallMode::Newobj { sig.params.len() } else { sig.arg_count() };
        let mut args = Vec::with_capacity(argc);
        for _ in 0..argc {
            args.push(self.pop()?.1);
        }
        args.reverse();
        self.max_window = self.max_window.max(argc + 3);
        for (j, r) in args.iter().enumerate() {
            let dst = self.reg(self.w + 1 + j)?;
            self.b.abc(Op::Move, dst, *r, 0);
        }
        let first = self.reg(self.w + 1)?;
        match op {
            ArrayOp::Ctor => {
                if args.len() != rank {
                    return Err("array constructors with lower bounds are not supported".into());
                }
                let dst = self.push_slot(Kind::Ref)?;
                if matches!(self.rt.ts.ty(array).kind, TypeKind::SzArray) {
                    self.ext2(extops::NEWARR, dst, first, 0, array.0);
                } else {
                    self.ext2(extops::NEWMDARR, dst, first, 0, array.0);
                }
            }
            ArrayOp::Get => {
                let idx = self.reg(self.w + 2)?;
                let (st, k) = self.store_kind_or_struct(elem)?;
                match k {
                    Some(k) => {
                        let dst = self.push_slot(k)?;
                        self.ext2(extops::MDELEM, dst, first, idx, rank as u32 | (st as u32) << 8);
                    }
                    None => {
                        let w = self.reg(self.w)?;
                        self.ext2(extops::MDELEM, w, first, idx, rank as u32 | extops::MD_ADDR);
                        let dst = self.push_temp(elem)?;
                        self.ext2(extops::COPY, dst, w, 0, elem.0);
                    }
                }
            }
            ArrayOp::Set => {
                let idx = self.reg(self.w + 2)?;
                let val = self.reg(self.w + 2 + rank)?;
                let (st, k) = self.store_kind_or_struct(elem)?;
                match k {
                    Some(_) => self.ext2(extops::MDELEM, val, first, idx, rank as u32 | (st as u32) << 8 | extops::MD_SET),
                    None => {
                        let w = self.reg(self.w)?;
                        self.ext2(extops::MDELEM, w, first, idx, rank as u32 | extops::MD_ADDR);
                        self.ext2(extops::COPY, w, val, 0, elem.0);
                    }
                }
                self.last_def = None;
            }
            ArrayOp::Address => {
                self.pin(Ent::new(Kind::Ref, Loc::Slot), first);
                let dst = self.push_slot(Kind::Ptr)?;
                let idx = self.reg(self.w + 2)?;
                self.ext2(extops::MDELEM, dst, first, idx, rank as u32 | extops::MD_ADDR);
            }
        }
        Ok(())
    }

    // ---- fields ------------------------------------------------------------------------------

    /// The instance field a token names, laid out, with the operand kind it yields.
    fn instance_field(&mut self, token: cildec::Token) -> Result<(FieldId, u32, Store, Kind, bool)> {
        let f = self.rt.ts.resolve_field_token(self.asm, token, &self.g.args)?;
        let (owner, fasm, fty, is_static) = {
            let fd = self.rt.ts.field(f);
            (fd.owner, fd.asm, fd.ty.clone(), fd.is_static())
        };
        if is_static {
            return Err("ldfld / stfld of a static field".into());
        }
        self.rt.ts.ensure_layout(owner)?;
        let (off, st) = {
            let fd = self.rt.ts.field(f);
            (fd.offset, fd.store)
        };
        let kind = kind_of(self.rt, fasm, &fty)?;
        if st == Store::Struct {
            return Err("fields of a value type need the value-type support (P1-2)".into());
        }
        Ok((f, off, st, kind, self.rt.ts.is_value_type(owner)))
    }

    fn field_op(&mut self, off: u32, st: Store, obj_kind: Kind, owner_is_value: bool) -> Result<u32> {
        let from_ptr = matches!(obj_kind, Kind::Ptr | Kind::Val | Kind::NI);
        let at = if from_ptr || (owner_is_value && obj_kind != Kind::Ref) { off } else { 8 + off };
        field_aux(at, st, from_ptr).ok_or_else(|| "field offset out of range".into())
    }

    // ---- the instructions --------------------------------------------------------------------

    /// Translate the P1-1 instruction `ins`; `Ok(false)` when it is not one of them.
    pub(super) fn object_insn(&mut self, i: usize, ins: &Instruction) -> Result<bool> {
        use OpCode::*;
        match ins.opcode {
            Callvirt => {
                let Operand::Method(t) = ins.operand else { return Err("bad callvirt operand".into()) };
                if self.devirt_equals == Some(i) {
                    self.devirt_equals = None;
                    self.compare_top(crate::extops::Cond::Eq)?;
                } else {
                    self.call_site(t, CallMode::Callvirt)?
                }
            }
            Newobj => {
                let Operand::Method(t) = ins.operand else { return Err("bad newobj operand".into()) };
                self.call_site(t, CallMode::Newobj)?
            }
            Ldfld => {
                let Operand::Field(t) = ins.operand else { return Err("bad ldfld operand".into()) };
                let (_, off, st, kind, value_owner) = self.instance_field(t)?;
                let (e, r) = self.pop()?;
                let aux = self.field_op(off, st, e.kind, value_owner)?;
                let dst = self.push_slot(kind)?;
                self.ext2(extops::LDFLD, dst, r, 0, aux);
            }
            Stfld => {
                let Operand::Field(t) = ins.operand else { return Err("bad stfld operand".into()) };
                let (_, off, st, _, value_owner) = self.instance_field(t)?;
                let (_ev, rv) = self.pop()?;
                let (eo, ro) = self.pop()?;
                let aux = self.field_op(off, st, eo.kind, value_owner)?;
                self.ext2(extops::STFLD, ro, rv, 0, aux);
                self.last_def = None;
            }
            Castclass | Isinst => {
                let Operand::Type(tok) = ins.operand else { return Err("bad cast operand".into()) };
                let t = self.type_arg(tok)?;
                let (_e, r) = self.pop()?;
                let dst = self.push_slot(Kind::Ref)?;
                let op = if ins.opcode == Castclass { extops::CASTCLASS } else { extops::ISINST };
                self.ext2(op, dst, r, 0, t.0);
            }
            Box => {
                let Operand::Type(tok) = ins.operand else { return Err("bad box operand".into()) };
                let t = self.type_arg(tok)?;
                if self.is_ref_type(t) {
                    return Ok(true);
                }
                if matches!(self.rt.ts.ty(t).kind, TypeKind::Struct) && self.rt.ts.prim_of_type(t).is_none() {
                    return Err("boxing a struct needs the value-type support (P1-2)".into());
                }
                self.rt.ts.ensure_layout(t)?;
                let depth = self.stack.len().checked_sub(1).ok_or("box on an empty stack")?;
                self.box_now(depth)?;
                let e = &mut self.stack[depth];
                e.boxed = Some((t, e.kind));
                e.kind = Kind::Ref;
            }
            UnboxAny => {
                let Operand::Type(tok) = ins.operand else { return Err("bad unbox.any operand".into()) };
                let t = self.type_arg(tok)?;
                if self.is_ref_type(t) {
                    let (_e, r) = self.pop()?;
                    let dst = self.push_slot(Kind::Ref)?;
                    self.ext2(extops::CASTCLASS, dst, r, 0, t.0);
                    return Ok(true);
                }
                let Some(p) = self.rt.ts.prim_of_type(t) else {
                    return Err("unboxing a struct needs the value-type support (P1-2)".into());
                };
                let kind = kind_of_store(Store::of_prim(p)).ok_or("unbox kind")?;
                let kind = if p == Prim::U4 || p == Prim::I4 { Kind::I4 } else { kind };
                if let Some(&Ent { boxed: Some((from, plain)), .. }) = self.stack.last() {
                    if plain == kind && self.rt.ts.prim_of_type(from) == Some(p) {
                        if let Some(e) = self.stack.last_mut() {
                            (e.kind, e.boxed) = (plain, None);
                        }
                        return Ok(true);
                    }
                }
                let (_e, r) = self.pop()?;
                let dst = self.push_slot(kind)?;
                self.ext2(extops::UNBOX, dst, r, 0, t.0);
            }
            Newarr => {
                let Operand::Type(tok) = ins.operand else { return Err("bad newarr operand".into()) };
                let elem = self.type_arg(tok)?;
                let arr = self.rt.ts.array_type(elem, 0)?;
                let (_e, r) = self.pop()?;
                let dst = self.push_slot(Kind::Ref)?;
                self.ext2(extops::NEWARR, dst, r, 0, arr.0);
            }
            Ldlen => {
                let (_e, r) = self.pop()?;
                let dst = self.push_slot(Kind::NI)?;
                self.ext1(extops::LDLEN, dst, r, 0);
            }
            LdelemI1 => self.ldelem(Store::I1)?,
            LdelemU1 => self.ldelem(Store::U1)?,
            LdelemI2 => self.ldelem(Store::I2)?,
            LdelemU2 => self.ldelem(Store::U2)?,
            LdelemI4 | LdelemU4 => self.ldelem(Store::I4)?,
            LdelemI8 => self.ldelem(Store::I8)?,
            LdelemI => self.ldelem(Store::NInt)?,
            LdelemR4 => self.ldelem(Store::R4)?,
            LdelemR8 => self.ldelem(Store::R8)?,
            LdelemRef => self.ldelem(Store::Ref)?,
            Ldelem => {
                let Operand::Type(tok) = ins.operand else { return Err("bad ldelem operand".into()) };
                let t = self.type_arg(tok)?;
                let (st, _) = self.store_kind(t)?;
                self.ldelem(st)?
            }
            StelemI1 => self.stelem(Store::I1, false)?,
            StelemI2 => self.stelem(Store::I2, false)?,
            StelemI4 => self.stelem(Store::I4, false)?,
            StelemI8 => self.stelem(Store::I8, false)?,
            StelemI => self.stelem(Store::NInt, false)?,
            StelemR4 => self.stelem(Store::R4, false)?,
            StelemR8 => self.stelem(Store::R8, false)?,
            StelemRef => self.stelem(Store::Ref, true)?,
            Stelem => {
                let Operand::Type(tok) = ins.operand else { return Err("bad stelem operand".into()) };
                let t = self.type_arg(tok)?;
                let (st, _) = self.store_kind(t)?;
                self.stelem(st, st == Store::Ref)?
            }
            Ldtoken => self.ldtoken(i, ins)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn ldelem(&mut self, st: Store) -> Result<()> {
        let (_ei, ri) = self.pop()?;
        let (_ea, ra) = self.pop()?;
        let kind = kind_of_store(st).ok_or("ldelem kind")?;
        let dst = self.push_slot(kind)?;
        self.ext2(extops::LDELEM, dst, ra, ri, st as u32);
        Ok(())
    }

    fn stelem(&mut self, st: Store, checked: bool) -> Result<()> {
        let (_ev, rv) = self.pop()?;
        let (_ei, ri) = self.pop()?;
        let (_ea, ra) = self.pop()?;
        let aux = st as u32 | if checked { extops::ELEM_CHECKED } else { 0 };
        self.ext2(extops::STELEM, ra, ri, rv, aux);
        self.last_def = None;
        Ok(())
    }

    /// The comparison instruction `i` makes when it is `==` or `!=` of `System.Type` and only the
    /// instruction before it leads there.
    fn type_comparison(&self, i: usize) -> Option<Cond> {
        let ins = &self.body.insns.get(i).filter(|_| !self.leaders[i] && !self.g.plan.dead[i])?.instruction;
        let is = |name| crate::generics::fold::is_member(&self.rt.ts, self.asm, ins, "System.Type", name);
        if is("op_Equality") {
            Some(Cond::Eq)
        } else {
            is("op_Inequality").then_some(Cond::Ne)
        }
    }

    /// `o.GetType() == typeof(T)` (and `!=`): the null check and a test for exactly `T`.
    fn exact_type_test(&mut self) -> Result<bool> {
        let i = self.cur_insn;
        let Some([call, load, handle]) = self.body.insns.get(i..i + 3) else { return Ok(false) };
        let (OpCode::Ldtoken, &Operand::Tok(tok)) = (load.instruction.opcode, &load.instruction.operand) else { return Ok(false) };
        let is = |ins: &Instruction, ty, name| crate::generics::fold::is_member(&self.rt.ts, self.asm, ins, ty, name);
        if self.constrained.is_some()
            || self.leaders[i + 1]
            || self.leaders[i + 2]
            || !is(&call.instruction, "System.Object", "GetType")
            || !is(&handle.instruction, "System.Type", "GetTypeFromHandle")
        {
            return Ok(false);
        }
        let Some(c) = self.type_comparison(i + 3) else { return Ok(false) };
        let t = self.rt.ts.resolve_type_token(self.asm, tok, &self.g.args)?;
        if self.depends_on_shared(t) {
            return Ok(false);
        }
        let (_e, r) = self.pop()?;
        self.b.ext(extops::NULLCHK, r, 0, 0);
        let dst = self.push_slot(Kind::I4)?;
        self.ext2(extops::ISTYPE, dst, r, 0, t.0);
        if c == Cond::Ne {
            let zero = self.push_slot(Kind::I4)?;
            self.load_number(zero, Value::i4(0));
            self.compare_top(Cond::Eq)?;
        }
        self.skip = 3;
        Ok(true)
    }

    /// `ldtoken T; call Type.GetTypeFromHandle` is `typeof(T)`; `ldtoken field; call
    /// RuntimeHelpers.InitializeArray` copies the field's data into the array on the stack.
    fn ldtoken(&mut self, i: usize, ins: &Instruction) -> Result<()> {
        let next = self.body.insns.get(i + 1).map(|f| f.instruction.clone());
        let callee_name = |t: &Translator<'_>, ins: &Instruction| -> Option<String> {
            let Operand::Method(m) = ins.operand else { return None };
            let a = t.rt.ts.universe.get(t.asm).clone();
            match m.table() {
                Some(TableId::MemberRef) => a.member_ref(m.rid()).ok().map(|r| r.name.to_string()),
                Some(TableId::MethodDef) => Some(a.method_name(m.rid()).to_string()),
                _ => None,
            }
        };
        let next_name = next.as_ref().filter(|n| n.opcode == OpCode::Call).and_then(|n| callee_name(self, n));
        let Operand::Tok(tok) = ins.operand else { return Err("bad ldtoken operand".into()) };
        if next.as_ref().is_some_and(|n| n.opcode == OpCode::Pop) && !self.leaders[i + 1] {
            // A discarded handle needs resolution, but no materialization.
            match tok.table() {
                Some(TableId::MethodDef | TableId::MethodSpec) => {
                    self.rt.ts.resolve_callee_in(self.asm, tok, &self.g.args)?;
                }
                Some(TableId::TypeDef | TableId::TypeRef | TableId::TypeSpec) => {
                    self.rt.ts.resolve_type_token(self.asm, tok, &self.g.args)?;
                }
                Some(TableId::Field) => {
                    self.rt.ts.resolve_field_ref(self.asm, tok)?;
                }
                _ => return Err("unsupported ldtoken operand".into()),
            }
            self.skip = 1;
            return Ok(());
        }
        match (tok.table(), next_name.as_deref()) {
            (Some(TableId::TypeDef | TableId::TypeRef | TableId::TypeSpec), Some("GetTypeFromHandle")) => {
                let exact = self.rt.ts.resolve_type_token(self.asm, tok, &self.g.args)?;
                if self.depends_on_shared(exact) {
                    let idx = self.lookup(LookupKind::TypeObject, tok);
                    let r = self.push_slot(Kind::Ref)?;
                    self.emit_lookup(r, idx);
                    self.skip = 1;
                    return Ok(());
                }
                let t = exact;
                let v = self.rt.type_object(t).map_err(|_| "System.Type is not available".to_string())?;
                let r = self.push_slot(Kind::Ref)?;
                self.load_const(r, Const::Type(t), v);
                self.skip = 1;
                // Runtime types are equal only to themselves.
                if let (Some(c), false) = (self.type_comparison(i + 2), self.leaders[i + 1]) {
                    if self.stack.len() >= 2 {
                        self.compare_top(c)?;
                        self.skip = 2;
                    }
                }
                Ok(())
            }
            (Some(TableId::Field), Some("InitializeArray")) => {
                let f = self.rt.ts.resolve_field_ref(self.asm, tok)?;
                let (_e, r) = self.pop()?;
                self.ext2(extops::INITARR, r, 0, 0, f.0);
                self.last_def = None;
                self.skip = 1;
                Ok(())
            }
            _ => Err(format!("ldtoken is only supported as typeof(T) and array data (next: {:?})", next.map(|n| (n.opcode, n.operand)))),
        }
    }
}
