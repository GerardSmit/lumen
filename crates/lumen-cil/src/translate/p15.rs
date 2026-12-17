//! Delegates and async in the translator (P1-5): `ldftn`, `ldvirtftn`, delegate `newobj` and
//! `Invoke`, calls into async methods and the `AsyncHelpers.Await*` family.

use cildec::Token;

use super::*;
use crate::async_rt::{self, AwaitKind};
use crate::delegates;
use crate::metadata::MethodSignature;
use crate::types::CallTarget as Callee;
use crate::types::TypeId;

const ASYNC_HELPERS: &str = "System.Runtime.CompilerServices.AsyncHelpers";

impl Translator<'_> {
    fn incoming_argument(&self, e: &Ent) -> Option<usize> {
        let at = e.incoming? as usize;
        // A fall-through join can keep the abstract entry from only one
        // predecessor, even when another predecessor loaded a local address.
        if at >= self.cur_insn || self.leaders[at + 1..=self.cur_insn].contains(&true) {
            return None;
        }
        let ins = &self.body.insns[at].instruction;
        let Operand::Var(index) = ins.operand else { return None };
        (ins.opcode.canonical() == OpCode::Ldarg).then_some(usize::from(index))
    }

    /// Only a caller-supplied managed pointer is independent of this
    /// activation. A local address, reassignment, or a pointer produced by
    /// arithmetic must keep its frame until the call returns.
    pub(super) fn incoming_byref(&mut self, e: &Ent) -> Option<TypeId> {
        let a = self.incoming_argument(e)?;
        if e.kind != Kind::Ptr || self.homes[a] != Home::Reg ||
            self.body.insns.iter().any(|f| {
                matches!(f.instruction.operand, Operand::Var(v) if v as usize == a)
                    && matches!(f.instruction.opcode.canonical(), OpCode::Starg | OpCode::Ldarga)
            })
        {
            return None;
        }
        let SigType::ByRef(inner) = self.arg_sig(a)? else { return None };
        self.sig_type(self.asm, &inner).ok()
    }

    /// A ref struct copy still borrows its original backing storage. Require
    /// an incoming value of the exact type and prove every use of its address
    /// is a readonly receiver. In particular stobj and writes via ldarga
    /// could have installed a reference to a local in the departing frame.
    pub(super) fn incoming_ref_struct(&mut self, e: &Ent, ty: TypeId) -> bool {
        let Some(index) = self.incoming_argument(e) else { return false };
        let Some(source) = self.arg_sig(index) else { return false };
        if e.kind != Kind::Val || self.sig_type(self.asm, &source).ok() != Some(ty) {
            return false;
        }
        for i in 0..self.body.insns.len() {
            let ins = &self.body.insns[i].instruction;
            if !matches!(ins.operand, Operand::Var(v) if usize::from(v) == index) {
                continue;
            }
            match ins.opcode.canonical() {
                OpCode::Starg => return false,
                OpCode::Ldarga if !self.readonly_receiver(i, ty) => return false,
                _ => {}
            }
        }
        true
    }

    fn readonly_receiver(&mut self, addr: usize, ty: TypeId) -> bool {
        const READONLY: &str = "System.Runtime.CompilerServices.IsReadOnlyAttribute";
        for i in addr + 1..self.body.insns.len() {
            let ins = &self.body.insns[i].instruction;
            if self.leaders[i] || !self.body.insns[i].prefixes.is_empty() {
                return false;
            }
            // Count only instructions with a single push and no pops. Any
            // other stack manipulation leaves the receiver's use ambiguous.
            match ins.opcode.canonical() {
                OpCode::Ldarg | OpCode::Ldloc | OpCode::Ldnull | OpCode::LdcI4
                    | OpCode::LdcI8 | OpCode::LdcR4 | OpCode::LdcR8 => continue,
                OpCode::Call => {
                    let Operand::Method(token) = ins.operand else { return false };
                    let Ok(Callee::Method(m)) = self.rt.ts.resolve_callee_in(self.asm, token, &self.g.args) else { return false };
                    let md = self.rt.ts.method(m);
                    return md.owner == ty && md.sig().has_this && !md.is_ctor()
                        && md.sig().params.len() == i - addr - 1
                        && (self.rt.ts.type_has_attribute(ty, READONLY) || self.rt.ts.method_has_attribute(m, READONLY));
                }
                _ => return false,
            }
        }
        false
    }

    /// The type and member name of a `MemberRef` call-site token, also behind a `MethodSpec`,
    /// without resolving anything.
    fn named_callee(&self, token: Token) -> Option<(String, String, Option<Vec<SigType>>)> {
        let asm = self.rt.ts.universe.get(self.asm).clone();
        match token.table()? {
            TableId::MemberRef => {
                let info = asm.member_ref(token.rid()).ok()?;
                let ty = self.rt.ts.token_type_name(self.asm, info.parent)?;
                Some((ty, info.name.to_string(), None))
            }
            TableId::MethodSpec => {
                let (inner, args) = asm.method_spec(token.rid()).ok()?;
                let (ty, name, _) = self.named_callee(inner)?;
                Some((ty, name, Some(args)))
            }
            _ => None,
        }
    }

    /// The await kind of a call to an `AsyncHelpers` waiting method, and the type of the value it
    /// produces.
    fn await_helper(&mut self, token: Token) -> Option<(AwaitKind, Option<SigType>)> {
        let (ty, name, inst) = self.named_callee(token)?;
        if ty != ASYNC_HELPERS {
            return None;
        }
        let asm = self.rt.ts.universe.get(self.asm).clone();
        let member = match token.table()? {
            TableId::MethodSpec => asm.method_spec(token.rid()).ok()?.0,
            _ => token,
        };
        let info = asm.member_ref(member.rid()).ok()?;
        let sig = crate::metadata::assembly::parse_method_sig(info.sig).ok()?;
        let param = match sig.params.first()? {
            SigType::Class(t) | SigType::ValueType(t) => self.rt.ts.token_type_name(self.asm, *t)?,
            SigType::GenericInst { def, .. } => self.rt.ts.token_type_name(self.asm, *def)?,
            _ => String::new(),
        };
        let kind = AwaitKind::of_helper(&name, &param)?;
        let result = if kind.has_result() { inst.and_then(|a| a.into_iter().next()) } else { None };
        Some((kind, result))
    }

    /// The type of the first parameter of the `AsyncHelpers` method at `token`, as instantiated at
    /// the call site (`TypeId(0)` for a task, which needs no type).
    fn awaited_type(&mut self, token: Token) -> Result<TypeId> {
        let asm = self.rt.ts.universe.get(self.asm).clone();
        let (member, inst) = match token.table() {
            Some(TableId::MethodSpec) => {
                let (m, a) = asm.method_spec(token.rid()).map_err(|e| e.to_string())?;
                (m, a)
            }
            _ => (token, Vec::new()),
        };
        let info = asm.member_ref(member.rid()).map_err(|e| e.to_string())?;
        let sig = crate::metadata::assembly::parse_method_sig(info.sig).map_err(|e| e.to_string())?;
        let Some(param) = sig.params.first() else { return Ok(TypeId(0)) };
        let mut method = Vec::with_capacity(inst.len());
        for t in &inst {
            let t = crate::generics::subst(t, &self.g.args);
            method.push(self.rt.ts.type_of_sig(self.asm, &t)?);
        }
        let args = crate::generics::GenericArgs { class: Vec::new(), method };
        self.rt.ts.type_of_sig_in(self.asm, param, &args)
    }

    fn is_named_call(&self, i: usize, member: &str) -> bool {
        let f = &self.body.insns[i];
        matches!((&f.instruction.opcode, &f.instruction.operand), (OpCode::Call | OpCode::Callvirt, Operand::Method(t))
            if self.named_callee(*t).is_some_and(|(_, n, _)| n == member))
    }

    fn is_await_call(&mut self, i: usize) -> bool {
        let f = &self.body.insns[i];
        let (OpCode::Call, Operand::Method(t)) = (&f.instruction.opcode, &f.instruction.operand) else { return false };
        let t = *t;
        self.await_helper(t).is_some()
    }

    /// How many instructions after the call at `i` are its awaiting: `call Await`, or
    /// `ldc.i4 b; call ConfigureAwait; call Await`. None of them may be a branch target.
    fn await_after(&mut self, i: usize) -> Option<usize> {
        let n = self.body.insns.len();
        if i + 1 < n && !self.leaders[i + 1] && self.is_await_call(i + 1) {
            return Some(1);
        }
        let ldc = |op: &OpCode| matches!(op, OpCode::LdcI40 | OpCode::LdcI41);
        if i + 3 < n
            && (1..=3).all(|k| !self.leaders[i + k])
            && ldc(&self.body.insns[i + 1].instruction.opcode)
            && self.is_named_call(i + 2, "ConfigureAwait")
            && self.is_await_call(i + 3)
        {
            return Some(3);
        }
        None
    }

    /// `call` hooks: `AsyncHelpers` awaits, and the awaited call of an async method from an async
    /// body. `Ok(true)` when the instruction was translated here.
    pub(super) fn p15_call(&mut self, i: usize, token: Token) -> Result<bool> {
        if let Some((kind, result)) = self.await_helper(token) {
            let (_e, r) = self.pop()?;
            let dst = match result {
                Some(t) => {
                    let k = kind_of(self.rt, self.asm, &crate::generics::subst(&t, &self.g.args))?;
                    self.push_slot(k)?
                }
                None => self.slot(self.stack.len())?,
            };
            let ty = self.awaited_type(token)?;
            self.ext2(extops::AWAIT, dst, r, 0, async_rt::Await { kind, ty }.encode());
            self.clear_unhoisted();
            return Ok(true);
        }
        if !self.async_body {
            return Ok(false);
        }
        let Ok(Callee::Method(m)) = self.rt.ts.resolve_callee_in(self.asm, token, &self.g.args) else { return Ok(false) };
        if !async_rt::is_async(self.rt, m) {
            return Ok(false);
        }
        let Some(skip) = self.await_after(i) else { return Ok(false) };
        let md = self.rt.ts.method(m);
        let (n, asm, ret) = (md.sig().arg_count(), md.asm, md.sig().ret.clone());
        let result = match async_rt::body_result(&ret) {
            Some(t) => Some(kind_of(self.rt, asm, &t.clone())?),
            None => None,
        };
        let body = self.rt.body_value(m);
        self.emit_call(n, (Const::Body(m), body), result, None)?;
        self.skip = skip;
        self.clear_unhoisted();
        Ok(true)
    }

    /// Clear the locals an await must not preserve (by-ref locals; ref structs and pinned ones
    /// are the value-type area's to add to `unhoisted`).
    fn clear_unhoisted(&mut self) {
        for k in 0..self.unhoisted.len() {
            let r = self.unhoisted[k];
            self.b.abc(Op::LoadNil, r, 0, 0);
        }
        self.last_def = None;
    }

    /// `ldftn`, `ldvirtftn`, `newobj` of a delegate and `callvirt` of its `Invoke`.
    pub(super) fn p15(&mut self, ins: &Instruction) -> Result<bool> {
        let Operand::Method(t) = ins.operand else { return Err("bad method operand".into()) };
        match ins.opcode {
            OpCode::Ldftn => {
                let mut target = self.rt.ts.resolve_callee_in(self.asm, t, &self.g.args)?;
                if let Some(prefix) = self.body.insns[self.cur_insn].prefixes.constrained {
                    // A pointer to T.M binds the static interface slot now.
                    // It may point to a MethodImpl or a default interface body.
                    let Callee::Method(decl) = target else { return Err("invalid constrained ldftn target".into()) };
                    let owner = self.rt.ts.resolve_type_token(self.asm, prefix, &self.g.args)?;
                    if !self.rt.ts.method(decl).is_static() || !self.rt.ts.method(decl).is_virtual() {
                        return Err("constrained ldftn requires a static virtual method".into());
                    }
                    self.require_exact(decl, t)?;
                    if self.depends_on_shared(owner) {
                        return Err(format!("constrained function pointer: {NEEDS_EXACT}"));
                    }
                    let m = self.rt.ts.resolve_implementation(owner, decl).ok_or_else(|| {
                        format!("System.MissingMethodException: {} has no implementation of {}.",
                            self.rt.ts.ty(owner).name, self.rt.ts.method_name(decl))
                    })?;
                    target = Callee::Method(m);
                }
                let (tag, payload) = match target {
                    Callee::Method(m) if self.rt.ts.method_has_attribute(m, "System.Runtime.InteropServices.UnmanagedCallersOnlyAttribute") => {
                        let r = self.push_slot(Kind::NI)?;
                        #[cfg(feature = "interop")]
                        {
                            let entry = crate::pinvoke::unmanaged_entry(self.rt, m)?;
                            self.load_const(r, Const::Entry(m), Value::NInt(entry as i64));
                        }
                        #[cfg(not(feature = "interop"))]
                        {
                            // Obtaining a reverse-call thunk requires native interop.
                            // Raise the exception at ldftn so managed handlers see it.
                            self.b.abc(Op::LoadNil, r, 0, 0);
                            self.ext2(extops::FNPTR, r, r, 0, crate::pinvoke::DISABLED_SITE);
                        }
                        return Ok(true);
                    }
                    Callee::Method(m) => {
                        self.require_exact(m, t)?;
                        (delegates::LDFTN_METHOD, m.0)
                    }
                    Callee::ArrayMethod { .. } => return Err("ldftn of an array method".into()),
                    Callee::Icall { key, .. } => {
                        let v = self.rt.icall_value(&key).ok_or_else(|| format!("missing internal call {key}"))?;
                        match self.rt.native_fnptr(v) {
                            delegates::FnPtr::Native(i) => (delegates::LDFTN_NATIVE, i),
                            _ => return Err("bad native function pointer".into()),
                        }
                    }
                };
                let r = self.push_slot(Kind::NI)?;
                let s = self.def_start();
                self.b.ext(extops::LDFTN, r, tag, 0);
                self.b.aux(payload);
                self.def_end(s, r);
                Ok(true)
            }
            OpCode::Ldvirtftn => {
                let Callee::Method(m) = self.rt.ts.resolve_callee_in(self.asm, t, &self.g.args)? else { return Err("ldvirtftn of an internal call".into()) };
                self.require_exact(m, t)?;
                let (_e, obj) = self.pop()?;
                let r = self.push_slot(Kind::NI)?;
                self.ext2(extops::LDVIRTFTN, r, obj, 0, m.0);
                Ok(true)
            }
            OpCode::Newobj | OpCode::Callvirt => {
                let Callee::Method(m) = self.rt.ts.resolve_callee_in(self.asm, t, &self.g.args)? else { return Ok(false) };
                self.delegate_call(m, ins.opcode == OpCode::Newobj)
            }
            _ => Ok(false),
        }
    }

    pub(super) fn delegate_call(&mut self, m: MethodId, newobj: bool) -> Result<bool> {
        let md = self.rt.ts.method(m);
        let owner = md.owner;
        if !self.rt.is_delegate_type(owner) {
            return Ok(false);
        }
        if newobj && md.is_ctor() {
            if self.depends_on_shared(owner) {
                return Err(format!("delegate of a shared instantiation: {NEEDS_EXACT}"));
            }
            let (_p, ptr) = self.pop()?;
            let (_o, target) = self.pop()?;
            let r = self.push_slot(Kind::Ref)?;
            self.ext2(extops::NEWDELEGATE, r, target, ptr, owner.0);
        } else if !newobj && md.name == "Invoke" {
            let (sig, sig_asm) = (md.sig().clone(), md.asm);
            let ret = if sig.returns_value() { Some(kind_of(self.rt, sig_asm, &sig.ret)?) } else { None };
            self.emit_invoke(sig.arg_count(), ret, sig_asm, &sig)?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    /// A call of the delegate under the arguments: the delegate is the callee of the window and
    /// the call rewrites it (`delegates::invoke`).
    fn emit_invoke(&mut self, n: usize, ret: Option<Kind>, asm: AsmId, sig: &MethodSignature) -> Result<()> {
        let mut args = Vec::with_capacity(n);
        for _ in 0..n {
            args.push(self.pop()?.1);
        }
        args.reverse();
        self.max_window = self.max_window.max(n + 2);
        for (j, r) in args.iter().enumerate() {
            let dst = self.reg(self.w + j)?;
            self.b.abc(Op::Move, dst, *r, 0);
        }
        let w = self.reg(self.w)?;
        self.b.abc(Op::Call, w, n as u8, ret.is_some() as u8 + 1);
        self.last_def = None;
        self.adopt_pins(asm, sig, None);
        if let Some(k) = ret {
            let dst = self.push_slot(k)?;
            self.mov(dst, w);
        }
        Ok(())
    }
}
