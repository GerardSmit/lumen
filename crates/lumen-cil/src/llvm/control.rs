//! Closed, non-escaping instance calls. The generated bridge is replaced
//! only after every IL instruction, signature and dispatch slot is proved.
//! The selected implementation still goes through ordinary CIL translation.
use super::protocol::Method;
use super::*;
use crate::types::Prim;
use cildec::OpCode;
use lumen_vm::bytecode::{Builder, jit::llvm::{ControlOp as C, ManagedBody}};

struct Target {
    method: MethodId,
    capture: Option<u32>,
}

pub(super) fn try_lower(
    rt: &mut Runtime, compiler: &mut Compiler, p: &Proto<Runtime>,
) -> Result<bool, String> {
    use OpCode::*;
    let id = p.data.method;
    let md = rt.ts.method(id);
    let sig = md.sig();
    if !md.is_static() || sig.has_this || !matches!(sig.ret, SigType::R8)
        || !matches!(sig.params.as_slice(), [SigType::R8, SigType::R8])
        || !p.data.lookups.is_empty() || rt.ts.ty(md.owner).cctor.is_some()
    {
        return Ok(false);
    }
    let entry = Method::load(rt, id)?;
    let il = &entry.il;
    if !il.handlers.is_empty() {
        let proof = caught(rt, id, &entry)?;
        compiler.add_caught_return(rt, p, super::protocol::normalized(id), proof)?;
        return Ok(true);
    }
    if !matches!(il.insns.first(), Some(i) if i.instruction.opcode == Newobj) {
        return Ok(false);
    }
    let target = if il.insns.iter().any(|i| i.instruction.opcode == Ldftn) {
        // Check the whole delegate protocol before falling back to record
        // lowering. A second capture usually introduces a display-class local.
        entry.check(rt, id, &[Newobj, Dup, Ldarg0, Stfld, Ldftn, Newobj, Ldarg1, Callvirt, Ret])?;
        if !il.locals.is_empty() { return Err("unproved delegate local layout".into()); }
        delegate(rt, &entry)?
    } else if il.locals.is_empty() && il.insns.get(3).is_some_and(|i| i.instruction.opcode == Call) {
        entry.check(rt, id, &[Newobj, Ldarg0, Ldarg1, Call, Ret])?;
        dispatch(rt, &entry)?
    } else { return Ok(false) };
    emit(rt, compiler, p, target)?;
    Ok(true)
}

/// The catch only discards the exact exception and selects a result.
/// Inverted unordered branches preserve the C# comparison for NaN.
fn caught(rt: &mut Runtime, id: MethodId, m: &Method)
    -> Result<lumen_vm::bytecode::jit::llvm::CaughtReturn, String>
{
    use cildec::{HandlerKind, OpCode::*, Operand};
    let il = &m.il;
    let [h] = il.handlers.as_slice() else { return Err("expected one typed catch".into()) };
    let HandlerKind::Catch(token) = h.kind else { return Err("expected a direct typed catch".into()) };
    if il.insns.len() != 14 || !matches!(il.locals.as_slice(), [SigType::R8]) {
        return Err("unsupported CIL exception body".into());
    }
    let opcode = |n: usize| il.insns[n].instruction.opcode;
    let param = |n| match opcode(n) {
        Ldarg0 => Ok(0), Ldarg1 => Ok(1), _ => Err("expected a direct argument in the exception path"),
    };
    let branch = match opcode(2) {
        BgeUnS => Op::JumpIfLt, BgtUnS => Op::JumpIfLe, BleUnS => Op::JumpIfGt,
        BltUnS => Op::JumpIfGe, BneUnS => Op::JumpIfEq,
        _ => return Err("unsupported exception comparison".into()),
    };
    m.check(rt, id, &[opcode(0), LdcR8, opcode(2), Newobj, Throw, opcode(5), Stloc0, LeaveS,
        Pop, opcode(9), Stloc0, LeaveS, Ldloc0, Ret])?;
    m.branches(&[(2, 5), (7, 12), (11, 12)])?;
    let Operand::R64(limit) = *m.operand(1) else { return Err("expected a double limit".into()) };
    let exception = rt.ts.known_type("System.ArgumentException")?;
    let ctor = m.callee(rt, 3)?;
    let catch = rt.ts.type_of_token(m.asm, token)?;
    let md = rt.ts.method(ctor);
    if catch != exception || md.owner != exception || !rt.ts.is_framework(md.asm)
        || !md.is_ctor() || md.is_static() || !md.sig().has_this || md.sig().returns_value()
        || !md.sig().params.is_empty() || md.sig().vararg || md.sig().unmanaged
        || h.try_offset != m.offset(0) || h.try_end() != m.offset(8)
        || h.handler_offset != m.offset(8) || h.handler_end() != m.offset(12)
    {
        return Err("unproved CIL exception type, constructor or handler".into());
    }
    Ok(lumen_vm::bytecode::jit::llvm::CaughtReturn {
        test: param(0)?, branch, limit, success: param(5)?, caught: param(9)?,
        line: m.offset(4) + 1, message: None,
    })
}

fn receiver(rt: &mut Runtime, entry: &Method) -> Result<(TypeId, Vec<u32>), String> {
    let ctor = entry.callee(rt, 0)?;
    let owner = rt.ts.method(ctor).owner;
    Ok((owner, receiver_layout(rt, owner, ctor)?))
}

fn delegate(rt: &mut Runtime, entry: &Method) -> Result<Target, String> {
    let (owner, fields) = receiver(rt, entry)?;
    let double = rt.ts.prim_type(Prim::R8)?;
    let field = entry.field(rt, 3, owner, double)?;
    let offset = rt.ts.field(field).offset;
    if fields != [offset] { return Err("delegate requires one double capture".into()); }
    let method = entry.callee(rt, 4)?;
    if rt.ts.method(method).owner != owner {
        return Err("unrelated delegate receiver".into());
    }
    let def = rt.ts.known_type("System.Func`2")?;
    let fun = rt.ts.instantiate_type(def, &[double, double])?;
    entry.call(rt, 5, fun, ".ctor", &[])?;
    entry.call(rt, 7, fun, "Invoke", &[])?;
    Ok(Target { method, capture: Some(offset) })
}

fn dispatch(rt: &mut Runtime, entry: &Method) -> Result<Target, String> {
    use OpCode::*;
    let (owner, fields) = receiver(rt, entry)?;
    if !fields.is_empty() { return Err("interface receiver must be stateless".into()); }
    let bridge = entry.callee(rt, 3)?;
    eligible(rt, bridge)?;
    let body = Method::load(rt, bridge)?;
    body.check(rt, bridge, &[Ldarg0, Ldarg1, Ldarg2, Callvirt, Ret])?;
    let md = rt.ts.method(bridge);
    let sig = md.sig().clone();
    if !md.is_static() || sig.has_this || rt.ts.ty(md.owner).cctor.is_some()
        || !body.il.handlers.is_empty() || !body.il.locals.is_empty()
        || !matches!(sig.params.as_slice(), [SigType::Class(_), SigType::R8, SigType::R8])
        || !matches!(sig.ret, SigType::R8)
    {
        return Err("expected a direct static interface bridge".into());
    }
    let interface = rt.ts.type_of_sig(body.asm, &sig.params[0])?;
    let decl = body.callee(rt, 3)?;
    let method = rt.ts.method(decl);
    if method.owner != interface || rt.ts.ty(interface).kind != TypeKind::Interface
        || !method.is_virtual() || method.is_static() || !method.sig().has_this
        || method.sig().generic_arity != 0 || method.sig().unmanaged || method.sig().vararg
        || !matches!(method.sig().params.as_slice(), [SigType::R8, SigType::R8])
        || !matches!(method.sig().ret, SigType::R8) || rt.ts.ty(interface).cctor.is_some()
        || !rt.ts.is_assignable(owner, interface)
    {
        return Err("unresolved interface signature or receiver".into());
    }
    let (method, unbox) = rt.ts.resolve_virtual(owner, decl)?;
    if unbox || rt.ts.method(method).owner != owner {
        return Err("expected an exact receiver implementation".into());
    }
    Ok(Target { method, capture: None })
}

fn emit(rt: &mut Runtime, compiler: &mut Compiler, root: &Proto<Runtime>, target: Target) -> Result<(), String> {
    eligible(rt, target.method)?;
    let md = rt.ts.method(target.method);
    let sig = md.sig();
    let captured = target.capture.is_some();
    let arity = if captured { 1 } else { 2 };
    if md.is_static() || !sig.has_this || sig.params.len() != arity
        || !sig.params.iter().all(|t| matches!(t, SigType::R8)) || !matches!(sig.ret, SigType::R8)
    {
        return Err("expected a double instance method".into());
    }
    let child = crate::translate::translate(rt, target.method)?;
    if !child.data.lookups.is_empty() || !child.data.eh.regions.is_empty()
        || usize::from(child.nparams) != arity + 1
    {
        return Err("indirect receiver or instance handler".into());
    }
    let mut implementation = ManagedBody::new(&child, 1..arity + 1);
    implementation.outer_cells = usize::from(captured);
    // Keep the receiver out of the arithmetic register set. Only exact
    // aliases in straight-line code may read its captured field.
    let mut receiver = HashSet::from([0usize]);
    for (pc, i) in child.insns() {
        let dst = i.a();
        if i.target(pc).is_some() { return Err("branch in instance receiver proof".into()); }
        if i.op() == Some(Op::Move) && receiver.contains(&i.b()) {
            receiver.insert(dst);
            implementation.ops.insert(pc, C::Metadata { dst }.into());
            continue;
        }
        if i.opcode() == extops::LDFLD {
            if !receiver.contains(&i.b()) || target.capture != Some(double_offset(&i)?) {
                return Err("unknown captured field".into());
            }
            implementation.ops.insert(pc, C::Read { dst, outer: true, field: 0 }.into());
        }
        receiver.remove(&dst);
    }

    // The verified entry only binds the method and forwards arguments.
    let mut b = Builder::<Runtime>::new(&root.name, 2, false);
    b.line(root.line_at(0));
    let bind = b.abc(Op::Move, 2, 0, 0);
    let call = b.abc(Op::Move, 2, 2, 0);
    b.abc(Op::Return, 2, 2, 0);
    let proto = b.finish(super::protocol::normalized(root.data.method)).map_err(|why| format!("invalid delegate entry: {why:?}"))?;
    proto.set_param_guards(crate::translate::facts::llvm_guards(rt.ts.method(root.data.method).sig()));
    let mut entry = ManagedBody::new(&proto, 0..2);
    if captured { entry.cells.push(0); }
    entry.ops.insert(bind, C::Closure { dst: 2, target: 1 }.into());
    let args = if captured { vec![1] } else { vec![0, 1] };
    entry.ops.insert(call, C::Call { dst: 2, callee: 2, args }.into());
    compiler.add_control(rt, &[entry, implementation], 0)
}
