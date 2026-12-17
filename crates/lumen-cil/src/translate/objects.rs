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

pub(super) enum TailRoots {
    None,
    /// jmp can pass updated byrefs, and ref structs can transfer new pins.
    Forward,
    /// Unchanged incoming byrefs need just the inherited owners, plus the
    /// original receiver if this call is dispatching through a box.
    Inherited(Option<u8>),
    /// Virtual dispatch can turn a box into an interior this pointer.
    Receiver(u8),
}

pub(super) struct TailArguments {
    pub(super) copies: Vec<(usize, TypeId)>,
    forward: bool,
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

/// Storage and direction for the element opcodes without a type token.
pub(super) fn array_access(op: OpCode) -> Option<(Store, bool)> {
    use OpCode::*;
    Some(match op {
        LdelemI1 => (Store::I1, false),
        LdelemU1 => (Store::U1, false),
        LdelemI2 => (Store::I2, false),
        LdelemU2 => (Store::U2, false),
        LdelemI4 | LdelemU4 => (Store::I4, false),
        LdelemI8 => (Store::I8, false),
        LdelemI => (Store::NInt, false),
        LdelemR4 => (Store::R4, false),
        LdelemR8 => (Store::R8, false),
        LdelemRef => (Store::Ref, false),
        StelemI1 => (Store::I1, true),
        StelemI2 => (Store::I2, true),
        StelemI4 => (Store::I4, true),
        StelemI8 => (Store::I8, true),
        StelemI => (Store::NInt, true),
        StelemR4 => (Store::R4, true),
        StelemR8 => (Store::R8, true),
        StelemRef => (Store::Ref, true),
        _ => return None,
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

    /// IL jmp forwards the current argument values, including starg and
    /// ldarga writes. A by-value struct may have a home in the departing
    /// frame. Copy it into storage whose lifetime follows the replacement
    /// frame, including through callbacks, further jumps and exceptions.
    pub(super) fn jmp_method(&mut self, token: cildec::Token) -> Result<()> {
        let CallTarget::Method(target) = self.rt.ts.resolve_callee_in(self.asm, token, &self.g.args)? else {
            return Err("jmp requires a managed method".into());
        };
        self.require_exact(target, token)?;
        let from = self.rt.ts.method(self.mid);
        let to = self.rt.ts.method(target);
        let sig = crate::generics::subst_method_sig(from.sig(), &self.g.args);
        if !self.stack.is_empty() || !self.eh.regions.is_empty() || self.filter.is_some()
            || self.async_body || sig.vararg || sig.unmanaged || self.nargs > self.anchor as usize
            || !self.rt.ts.sigs_match(from.asm, &sig, to.asm, to.sig())
            || (sig.has_this && from.owner != to.owner)
        {
            return Err("jmp requires a matching managed signature and no active handler".into());
        }
        let w = self.reg(self.w)?;
        self.max_window = self.max_window.max(self.nargs + 1);
        let pins = self.arg_kinds.contains(&Kind::Ptr) || self.transfers;
        let mut copies = Vec::new();
        let f = self.rt.method_value(target);
        self.load_const(w, Const::Method(target), f);
        for i in 0..self.nargs {
            let dst = self.reg(self.w + 1 + i)?;
            let src = if self.arg_kinds[i] == Kind::Val {
                let t = self.struct_type_of(self.asm, &sig.params[i - usize::from(sig.has_this)])?;
                copies.push((i, t));
                self.arg_reg(i)?
            } else {
                self.ldarg(i)?;
                self.pop()?.1
            };
            self.mov(dst, src);
        }
        self.tail_window(w, self.nargs, &copies, if pins { TailRoots::Forward } else { TailRoots::None })
    }

    /// The argument window is complete, so its original evaluation slots
    /// are now free. The last two reserved slots hold the owner and scratch
    /// pointer while moving aggregates out of the departing frame.
    pub(super) fn tail_window(&mut self, w: u8, argc: usize, copies: &[(usize, TypeId)], roots: TailRoots) -> Result<()> {
        let hold = if !copies.is_empty() || !matches!(roots, TailRoots::None) {
            let owner = w - 1;
            let scratch = w - 2;
            let mut size = 8u32;
            let mut refs = vec![0];
            let mut offsets = Vec::with_capacity(copies.len());
            for &(_, ty) in copies {
                self.rt.ts.ensure_layout(ty)?;
                let td = self.rt.ts.ty(ty);
                let offset = size;
                size = size.checked_add(td.obj.size.get()).and_then(|n| n.checked_next_multiple_of(8))
                    .filter(|&n| n <= u32::MAX - 16).ok_or("tail argument storage overflow")?;
                refs.extend(td.mt.ref_offsets().iter().map(|&off| offset + off));
                offsets.push(offset);
            }
            let ty = self.rt.ts.frame_type(size, &refs);
            self.ext2(extops::FRAME, owner, 0, 0, ty.0 | extops::FRAME_HEAP);
            match roots {
                TailRoots::None => {}
                TailRoots::Forward => {
                    self.b.ext(extops::TAIL_PINS, owner, self.pin_base as u8, self.pin_hint as u8);
                    self.last_def = None;
                }
                TailRoots::Inherited(saved) => {
                    self.b.ext(extops::TAIL_PINS, owner, saved.unwrap_or(0), u8::from(saved.is_some()));
                    self.last_def = None;
                }
                TailRoots::Receiver(saved) => {
                    // This call cannot forward byrefs. Keep just its receiver,
                    // so repeated virtual transfers release the earlier boxes.
                    let aux = field_aux(8, Store::Ref, false).expect("first reference of tail storage");
                    self.ext2(extops::STFLD, owner, saved, 0, aux);
                }
            }
            for (&(i, ty), offset) in copies.iter().zip(offsets) {
                let dst = self.reg(self.w + 1 + i)?;
                self.mov(scratch, dst);
                self.ext2(extops::LEA, dst, owner, 0, offset);
                self.ext2(extops::COPY, dst, scratch, 0, ty.0);
            }
            owner + 1
        } else {
            0
        };
        self.frame_end();
        self.b.abc(Op::TailCall, w, (argc + 1) as u8, hold);
        self.reachable = false;
        Ok(())
    }

    /// LDVIRT and FNPTR can replace a box with a pointer into it. Save the
    /// original before dispatch. With other byrefs, merge it into the pins
    /// that already follow those arguments across the transfer.
    pub(super) fn tail_roots(&mut self, plan: &TailArguments, argc: usize, receiver: Option<u8>) -> Result<TailRoots> {
        if plan.forward && self.transfers {
            if let Some(src) = receiver {
                self.pin_owner(Kind::Ref, src);
            }
            return Ok(TailRoots::Forward);
        }
        let saved = if let Some(src) = receiver {
            self.max_window = self.max_window.max(argc + 2);
            let dst = self.reg(self.w + argc + 1)?;
            self.mov(dst, src);
            Some(dst)
        } else {
            None
        };
        // Avoid keeping a chain of unrelated temporary owners from each
        // frame when we only forwarded an incoming ref or struct this.
        Ok(if plan.forward {
            TailRoots::Inherited(saved)
        } else {
            saved.map_or(TailRoots::None, TailRoots::Receiver)
        })
    }

    /// An implicit tail call has no provenance proof. Explicit sites supply
    /// their evaluation stack so unchanged incoming byrefs can be recognised.
    pub(super) fn tail_arguments(
        &mut self, asm: AsmId, sig: &MethodSignature, ret: Option<Kind>,
        actuals: &[Ent], mut owner: Option<TypeId>,
    ) -> Result<Option<TailArguments>> {
        if sig.vararg || sig.unmanaged ||
            self.rt.ts.method(self.mid).impl_flags & 0x20 != 0 ||
            ret != self.ret_kind ||
            ret == Some(Kind::Ptr) || !self.stack.is_empty() || self.filter.is_some() ||
            self.async_body || !self.eh.regions.is_empty() ||
            !self.body.insns.get(self.cur_insn + 1).is_some_and(|i| i.instruction.opcode == OpCode::Ret) ||
            // With no outgoing arguments there is no address to forward.
            // frame_end releases the localloc blocks before dispatch.
            (sig.arg_count() != 0 && self.body.insns.iter().any(|i| i.instruction.opcode == OpCode::Localloc))
        {
            return Ok(None);
        }
        if ret == Some(Kind::Val) {
            let target = self.struct_type_of(asm, &sig.ret)?;
            if self.ret_ty != Some(target) || self.rt.ts.is_byref_like(target) || self.depends_on_shared(target) {
                return Ok(None);
            }
        }
        if ret == Some(Kind::I4) {
            let ours = crate::generics::subst(&self.rt.ts.method(self.mid).sig().ret, &self.g.args);
            // Both full-width forms already carry the same 32 bits. Narrow
            // returns can still need sign/zero extension in the caller.
            let full = matches!(ours, SigType::I4 | SigType::U4) && matches!(sig.ret, SigType::I4 | SigType::U4);
            if !full && self.rt.ts.canon(self.asm, &ours) != self.rt.ts.canon(asm, &sig.ret) {
                return Ok(None);
            }
        }
        let mut forward = false;
        if sig.has_this && !actuals.is_empty() {
            match actuals[0].kind {
                Kind::Ref => {}
                Kind::Ptr => {
                    let Some(source) = self.incoming_byref(&actuals[0]) else { return Ok(None) };
                    if owner.is_some_and(|ty| ty != source) {
                        return Ok(None);
                    }
                    owner = Some(source);
                    forward = true;
                }
                _ => return Ok(None),
            }
        }
        let mut copies = Vec::new();
        for (i, ty) in sig.params.iter().enumerate() {
            let slot = i + usize::from(sig.has_this);
            match kind_of(self.rt, asm, ty)? {
                Kind::Ptr => {
                    let SigType::ByRef(inner) = ty else { return Ok(None) };
                    let Some(source) = actuals.get(slot).and_then(|e| self.incoming_byref(e)) else { return Ok(None) };
                    if self.sig_type(asm, inner).ok() != Some(source) {
                        return Ok(None);
                    }
                    forward = true;
                }
                Kind::Val => {
                    let t = self.struct_type_of(asm, ty)?;
                    if self.depends_on_shared(t) {
                        return Ok(None);
                    }
                    if self.rt.ts.is_byref_like(t) {
                        if !actuals.get(slot).is_some_and(|e| self.incoming_ref_struct(e, t)) {
                            return Ok(None);
                        }
                        forward = true;
                    }
                    copies.push((slot, t));
                }
                _ => {}
            }
        }
        // The surviving caller adopts the replacement's return pins using
        // this method's signature. Both sides must agree on that protocol.
        if (self.transfers && !forward) || self.rt.sig_carries(asm, sig, owner) != self.transfers {
            return Ok(None);
        }
        Ok(Some(TailArguments { copies, forward }))
    }

    /// Direct recursion and same-type generic forwarding cannot use the
    /// small-body inliner. Replace the frame when the transfer is free of
    /// argument storage, method-entry work and observable debugger frames.
    fn implicit_tail(&self, m: MethodId, mode: CallMode, ret: Option<Kind>) -> bool {
        if mode != CallMode::Call || self.in_candidate || self.has_frame || ret == Some(Kind::Val)
            || self.body.insns[self.cur_insn].instruction.opcode != OpCode::Call
            || !self.body.insns.get(self.cur_insn + 1).is_some_and(|i| i.instruction.opcode == OpCode::Ret)
        {
            return false;
        }
        let caller = self.rt.ts.method(self.mid);
        let callee = self.rt.ts.method(m);
        // Generic bodies translate the open definition with a separate
        // (sometimes canonical) context. The callee already names its
        // instantiated owner. Require the exact same class arguments.
        let owner = self.rt.ts.ty(callee.owner);
        let same_type = caller.owner == callee.owner || (owner.generic_def == Some(caller.owner)
            && owner.generic_args == self.g.args.class);
        (self.mid == m || callee.inst.is_some())
            && same_type
            && !callee.is_virtual()
            && !caller.name.starts_with('.')
            && !callee.name.starts_with('.')
            // NoInlining on the target still gets a real target frame.
            // Apply the stronger frame-preservation rule to the caller.
            && caller.impl_flags & (0x08 | 0x20 | 0x40) == 0
            && callee.impl_flags & (0x20 | 0x40) == 0
            && !self.rt.debug.attached()
    }

    pub(super) fn call_site(&mut self, token: cildec::Token, mode: CallMode) -> Result<()> {
        let target = self.rt.ts.resolve_callee_in(self.asm, token, &self.g.args)?;
        if let CallTarget::ArrayMethod { array, op, sig } = &target {
            return self.array_method(*array, *op, sig, mode, self.body.insns[self.cur_insn].prefixes.readonly);
        }
        let dynamic = match &target {
            CallTarget::Method(m) if self.rt.ts.method(*m).sig().vararg && self.vararg_site(token, *m, mode)? => return Ok(()),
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
            CallTarget::ArrayMethod { array, op, sig } => return self.array_method(array, op, &sig, mode, false),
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
        let explicit = self.body.insns[self.cur_insn].prefixes.tail;
        let actuals = if explicit { self.stack.clone() } else { Vec::new() };
        let mut args = Vec::with_capacity(argc);
        let mut reference_this = false;
        // Arguments are popped right-to-left. The receiver, if present,
        // follows the last explicit parameter and retains its own kind.
        let mut params = sig.params.iter().rev();
        for _ in 0..argc {
            if let Some(ty) = params.next() {
                self.normalize_numeric_argument(sig_asm, ty)?;
            }
            let (arg, r) = self.pop()?;
            reference_this = arg.kind == Kind::Ref;
            args.push(r);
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
        let tail = match method {
            Some(m) if !direct && (explicit || self.implicit_tail(m, mode, ret)) &&
                (virt || self.rt.ts.method(m).imp == crate::types::MethodImpl::Il) &&
                (!sig.has_this || (reference_this && self.is_ref_type(self.rt.ts.method(m).owner))
                    || (explicit && !virt && !reference_this && !self.is_ref_type(self.rt.ts.method(m).owner))) => {
                let owner = self.rt.ts.method(m).owner;
                self.tail_arguments(sig_asm, &sig, ret, &actuals, Some(owner))?.filter(|plan| explicit || plan.copies.is_empty())
            }
            _ => None,
        };
        if tail.is_none() && !self.in_candidate && !virt && !direct && dynamic.is_none() {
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
        let roots = if let Some(plan) = &tail {
            self.tail_roots(plan, argc, virt.then(|| args[0]))?
        } else {
            TailRoots::None
        };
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
        if let Some(plan) = tail {
            return self.tail_window(w, argc, &plan.copies, roots);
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

    fn array_method(&mut self, array: TypeId, op: ArrayOp, sig: &MethodSignature, mode: CallMode, readonly: bool) -> Result<()> {
        let (rank, elem) = match self.rt.ts.ty(array).kind {
            TypeKind::Array { rank } => (rank as usize, self.rt.ts.ty(array).element),
            TypeKind::SzArray => (1, self.rt.ts.ty(array).element),
            _ => return Err("array method on a non-array type".into()),
        };
        let elem = elem.ok_or("array type without an element type")?;
        if self.depends_on_shared(elem) {
            return Err(format!("array method of a shared instantiation: {NEEDS_EXACT}"));
        }
        let sz = matches!(self.rt.ts.ty(array).kind, TypeKind::SzArray);
        let bounds = op == ArrayOp::Ctor && !sz && sig.params.len() == 2 * rank;
        let indices = if bounds { 2 * rank } else { rank };
        if !sig.has_this || (op == ArrayOp::Ctor) != (mode == CallMode::Newobj)
            || sig.params.len() != indices + usize::from(op == ArrayOp::Set)
            || !sig.params[..indices].iter().all(|t| matches!(t, SigType::I4))
        {
            return Err("invalid array method signature".into());
        }
        let argc = if mode == CallMode::Newobj { sig.params.len() } else { sig.arg_count() };
        let mut args = Vec::with_capacity(argc);
        for _ in 0..argc {
            args.push(self.pop()?);
        }
        args.reverse();
        // Only the indices need contiguous registers. Copying an array
        // or stored value into the call window can leave a counted handle
        // in a local slot of the next, shorter call.
        let start = usize::from(op != ArrayOp::Ctor);
        let idx = self.operand_range(start, &mut args[start..start + indices])?;
        let first = args[0].1;
        match op {
            ArrayOp::Ctor => {
                let dst = self.push_slot(Kind::Ref)?;
                if sz {
                    self.ext2(extops::NEWARR, dst, idx, 0, array.0);
                } else {
                    self.ext2(extops::NEWMDARR, dst, idx, u8::from(bounds), array.0);
                }
            }
            ArrayOp::Get => {
                let (st, k) = self.store_kind_or_struct(elem)?;
                match k {
                    Some(k) => {
                        let dst = self.push_slot(k)?;
                        self.ext2(extops::MDELEM, dst, first, idx, rank as u32 | (st as u32) << 8);
                    }
                    None => {
                        let w = self.reg(self.w)?;
                        self.ext2(extops::MDELEM, w, first, idx, rank as u32 | extops::MD_ADDR);
                        self.copy_interior(elem, args[0])?;
                    }
                }
            }
            ArrayOp::Set => {
                let val = args[1 + rank].1;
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
                self.release_popped(args[1 + rank]);
                self.release_popped(args[0]);
            }
            ArrayOp::Address => {
                self.pin(args[0].0, first);
                let dst = self.push_slot(Kind::Ptr)?;
                let address = rank as u32 | extops::MD_ADDR;
                if !readonly && self.store_kind_or_struct(elem)?.0 == Store::Ref {
                    // The array may occupy dst. Preserve it for the type
                    // check, which follows the null and bounds checks.
                    let w = self.reg(self.w)?;
                    self.ext2(extops::MDELEM, w, first, idx, address);
                    self.ext2(extops::ARRAY_REF, first, 0, 0, elem.0);
                    self.last_def = None;
                    self.mov(dst, w);
                } else {
                    self.ext2(extops::MDELEM, dst, first, idx, address);
                }
            }
        }
        Ok(())
    }

    pub(super) fn cast_object(&mut self, ty: TypeId, checked: bool) -> Result<()> {
        let (_, src) = self.pop()?;
        let dst = self.push_slot(Kind::Ref)?;
        let op = if checked { extops::CASTCLASS } else { extops::ISINST };
        self.ext2(op, dst, src, 0, ty.0);
        Ok(())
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
            Castclass | Isinst => {
                let Operand::Type(tok) = ins.operand else { return Err("bad cast operand".into()) };
                let t = self.type_arg(tok)?;
                self.cast_object(t, ins.opcode == Castclass)?;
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
                    self.cast_object(t, true)?;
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
            Ldtoken => self.ldtoken(i, ins)?,
            op => {
                let (st, write) = if matches!(op, Ldelem | Stelem) {
                    let Operand::Type(tok) = ins.operand else { return Err("bad array element operand".into()) };
                    let t = self.type_arg(tok)?;
                    (self.store_kind(t)?.0, op == Stelem)
                } else {
                    let Some(access) = array_access(op) else { return Ok(false) };
                    access
                };
                if write {
                    self.stelem(st, st == Store::Ref)?;
                } else {
                    self.ldelem(st)?;
                }
            }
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
        let value = self.pop()?;
        let (_ei, ri) = self.pop()?;
        let array = self.pop()?;
        let aux = st as u32 | if checked { extops::ELEM_CHECKED } else { 0 };
        self.ext2(extops::STELEM, array.1, ri, value.1, aux);
        self.last_def = None;
        self.release_popped(value);
        self.release_popped(array);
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

    /// Only fuse an exact CoreLib consumer on a private fallthrough edge.
    /// A bare token (including a token kept in a local) is a real struct.
    fn ldtoken(&mut self, i: usize, ins: &Instruction) -> Result<()> {
        let Operand::Tok(tok) = ins.operand else { return Err("bad ldtoken operand".into()) };
        let h = self.rt.ts.resolve_handle(self.asm, tok, &self.g.args)?;
        let next = self.body.insns.get(i + 1).filter(|_| !self.leaders[i + 1]).map(|n| &n.instruction);
        if next.is_some_and(|n| n.opcode == OpCode::Pop) {
            self.skip = 1;
            return Ok(());
        }
        let consumes = |ty, name| next.is_some_and(|n| {
            n.opcode == OpCode::Call && crate::generics::fold::is_member(&self.rt.ts, self.asm, n, ty, name)
        });
        let typeof_call = matches!(h, TokenHandle::Type(_)) && consumes("System.Type", "GetTypeFromHandle");
        if let (TokenHandle::Field(f), Some(Instruction { opcode: OpCode::Call, operand: Operand::Method(m), .. })) = (h, next) {
            if self.field_initializer(f, *m)? {
                self.last_def = None;
                self.skip = 1;
                return Ok(());
            }
        }
        let name = h.name();
        let (shared, kind) = match h {
            TokenHandle::Type(t) => (self.depends_on_shared(t), LookupKind::TypeObject),
            TokenHandle::Method(m) => (self.method_depends_on_shared(m), LookupKind::MemberHandle),
            TokenHandle::Field(f) => (self.depends_on_shared(self.rt.ts.field(f).owner), LookupKind::MemberHandle),
        };
        let dst = if typeof_call { self.push_slot(Kind::Ref)? } else { self.reg(self.w)? };
        if shared {
            let idx = self.lookup(kind, tok);
            self.emit_lookup(dst, idx);
        } else {
            let v = self.rt.handle_object(h).map_err(|_| format!("cannot materialize {name}"))?;
            self.load_const(dst, Const::Handle(h), v);
        }
        if !typeof_call {
            return self.push_handle(name, dst);
        }
        self.skip = 1;
        if let Some(c) = self.type_comparison(i + 2) {
            if self.stack.len() >= 2 {
                self.compare_top(c)?;
                self.skip = 2;
            }
        }
        Ok(())
    }
}
