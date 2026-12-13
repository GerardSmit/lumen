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
        let (n, asm, ret) = (md.sig.arg_count(), md.asm, md.sig.ret.clone());
        let result = match async_rt::body_result(&ret) {
            Some(t) => Some(kind_of(self.rt, asm, &t.clone())?),
            None => None,
        };
        let body = self.rt.body_value(m);
        self.emit_call(n, (format!("body:{}", m.0), body), result, None)?;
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
                let (tag, payload) = match self.rt.ts.resolve_callee_in(self.asm, t, &self.g.args)? {
                    Callee::Method(m) if self.rt.ts.method_has_attribute(m, "System.Runtime.InteropServices.UnmanagedCallersOnlyAttribute") => {
                        let entry = crate::pinvoke::unmanaged_entry(self.rt, m)?;
                        let r = self.push_slot(Kind::NI)?;
                        self.load_const(r, format!("uco:{}", m.0), Value::NInt(entry as i64));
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
            OpCode::Newobj => {
                let Callee::Method(m) = self.rt.ts.resolve_callee_in(self.asm, t, &self.g.args)? else { return Ok(false) };
                let md = self.rt.ts.method(m);
                let owner = md.owner;
                if !md.is_ctor() || !self.rt.is_delegate_type(owner) {
                    return Ok(false);
                }
                if self.depends_on_shared(owner) {
                    return Err(format!("delegate of a shared instantiation: {NEEDS_EXACT}"));
                }
                let (_p, ptr) = self.pop()?;
                let (_o, target) = self.pop()?;
                let r = self.push_slot(Kind::Ref)?;
                self.ext2(extops::NEWDELEGATE, r, target, ptr, owner.0);
                Ok(true)
            }
            OpCode::Callvirt => {
                let Callee::Method(m) = self.rt.ts.resolve_callee_in(self.asm, t, &self.g.args)? else { return Ok(false) };
                let md = self.rt.ts.method(m);
                if !self.rt.is_delegate_type(md.owner) || &*md.name != "Invoke" {
                    return Ok(false);
                }
                let (sig, sig_asm) = (md.sig.clone(), md.asm);
                let ret = if sig.returns_value() { Some(kind_of(self.rt, sig_asm, &sig.ret)?) } else { None };
                self.emit_invoke(sig.arg_count(), ret, sig_asm, &sig)?;
                Ok(true)
            }
            _ => Ok(false),
        }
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
