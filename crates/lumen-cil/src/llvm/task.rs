//! Specialize a closed C# builder protocol. An awaitable import is an
//! incomplete host task with one double completion. Its awaiter cannot
//! escape. We check the entry, both branches of MoveNext and its handler
//! before replacing the generated bookkeeping by the VM's task operations.
//! Unknown compiler shapes and observable side effects fail closed.
use super::*;
use super::protocol::Method;
use crate::types::Prim;
use cildec::{HandlerKind, OpCode, Operand};
use lumen_vm::aot_abi as abi;
use lumen_vm::bytecode::{Builder, jit::llvm::{ResumeBody, ResumeOp}};

pub(super) fn lower(rt: &mut Runtime, compiler: &mut Compiler, root: &Proto<Runtime>) -> Result<(), String> {
    let (constant, op, line) = prove(rt, root.data.method)
        .map_err(|why| format!("unsupported CIL task: {why}"))?;
    let mut b = Builder::<Runtime>::new(&root.name, 1, false);
    b.line(line);
    // The marker is consumed by ResumeBody. The remainder is ordinary
    // scalar bytecode shared with every other frontend.
    let site = b.abc(Op::Move, 0, 0, 0);
    let k = b.konst(Value::R8(constant));
    b.load_k(1, k);
    b.abc(op, 0, 0, 1);
    b.abc(Op::Return, 0, 2, 0);
    let p = b.finish(super::protocol::normalized(root.data.method)).map_err(|e| format!("invalid CIL task continuation: {e:?}"))?;
    let mut plan = ResumeBody::new(&p, 0..1, abi::TASK);
    plan.ops.insert(site, ResumeOp::Pause { src: 0, dst: 0, reason: abi::WAITING, next: site + 1 });
    compiler.add_resumable(plan)
}

fn prove(rt: &mut Runtime, root: MethodId) -> Result<(f64, Op, u32), String> {
    use OpCode::*;
    let md = rt.ts.method(root);
    let sig = md.sig().clone();
    if md.sig().has_this || sig.params.len() != 1 || rt.ts.ty(md.owner).cctor.is_some() {
        return Err("expected a static method with one awaitable".into());
    }
    let entry = Method::load(rt, root)?;
    entry.check(rt, root, &[
        LdlocaS, Call, Stfld, LdlocaS, Ldarg0, Stfld, LdlocaS, LdcI4M1, Stfld,
        LdlocaS, Ldflda, LdlocaS, Call, LdlocaS, Ldflda, Call, Ret,
    ])?;
    if !entry.il.handlers.is_empty() || entry.il.locals.len() != 1
        || [0, 3, 6, 9, 11, 13].iter().any(|&n| !matches!(entry.operand(n), Operand::Var(0))) {
        return Err("unexpected state machine local".into());
    }
    let state = rt.ts.type_of_sig(entry.asm, &entry.il.locals[0])?;
    rt.ts.ensure_layout(state)?;
    let td = rt.ts.ty(state);
    if td.kind != TypeKind::Struct || td.cctor.is_some() || td.def.map(|d| d.asm) != Some(entry.asm)
        || td.generic_params != 0 || td.fields.len() != 4 {
        return Err("expected a closed, four-field state machine".into());
    }
    let mut steps = td.methods.iter().copied().filter(|&m| rt.ts.method(m).name == "MoveNext");
    let step = steps.next().ok_or("missing MoveNext")?;
    if steps.next().is_some() || !rt.ts.method(step).sig().has_this
        || rt.ts.method(step).sig().returns_value() || !rt.ts.method(step).sig().params.is_empty() {
        return Err("ambiguous MoveNext".into());
    }
    let double = rt.ts.prim_type(Prim::R8)?;
    let int = rt.ts.prim_type(Prim::I4)?;
    let exception = rt.ts.known_type("System.Exception")?;
    let mut closed = |name| -> Result<TypeId, String> {
        let def = rt.ts.known_type(name)?;
        rt.ts.instantiate_type(def, &[double])
    };
    let task = closed("System.Threading.Tasks.Task`1")?;
    let builder = closed("System.Runtime.CompilerServices.AsyncTaskMethodBuilder`1")?;
    let awaiter = closed("System.Runtime.CompilerServices.TaskAwaiter`1")?;
    if rt.ts.type_of_sig(entry.asm, &sig.params[0])? != task || rt.ts.type_of_sig(entry.asm, &sig.ret)? != task {
        return Err("expected Task<double> input and output".into());
    }
    let build = entry.field(rt, 2, state, builder)?;
    let gate = entry.field(rt, 5, state, task)?;
    let status = entry.field(rt, 8, state, int)?;
    if entry.field(rt, 10, state, builder)? != build || entry.field(rt, 14, state, builder)? != build {
        return Err("inconsistent task builder".into());
    }
    entry.call(rt, 1, builder, "Create", &[])?;
    entry.call(rt, 12, builder, "Start", &[state])?;
    entry.call(rt, 15, builder, "get_Task", &[])?;

    // The type must actually dispatch IAsyncStateMachine.MoveNext to
    // this body. An explicit override on another method is not equivalent.
    let iface = rt.ts.known_type("System.Runtime.CompilerServices.IAsyncStateMachine")?;
    let decl = rt.ts.method_named(iface, "MoveNext", 0).ok_or("missing IAsyncStateMachine.MoveNext")?;
    if rt.ts.resolve_virtual(state, decl)?.0 != step {
        return Err("unexpected state machine interface dispatch".into());
    }
    let mut ops = [
        Ldarg0, Ldfld, Stloc0, Ldloc0, BrfalseS, Ldarg0, Ldfld, Callvirt, Stloc2,
        LdlocaS, Call, BrtrueS, Ldarg0, LdcI40, Dup, Stloc0, Stfld, Ldarg0, Ldloc2, Stfld,
        Ldarg0, Ldflda, LdlocaS, Ldarg0, Call, LeaveS, Ldarg0, Ldfld, Stloc2, Ldarg0, Ldflda,
        Initobj, Ldarg0, LdcI4M1, Dup, Stloc0, Stfld, LdlocaS, Call, LdcR8, Add, Stloc1, LeaveS,
        Stloc3, Ldarg0, LdcI4S, Stfld, Ldarg0, Ldflda, Ldloc3, Call, LeaveS,
        Ldarg0, LdcI4S, Stfld, Ldarg0, Ldflda, Ldloc1, Call, Ret,
    ];
    let body = Method::load(rt, step)?;
    let code = &body.il;
    let op = match code.insns.get(40).map(|i| i.instruction.opcode) {
        Some(Add) => Op::Add, Some(Sub) => Op::Sub, Some(Mul) => Op::Mul,
        _ => return Err(format!("unexpected continuation: {:?}",
                code.insns.iter().take(80).map(|i| i.instruction.opcode).collect::<Vec<_>>())),
    };
    ops[40] = code.insns[40].instruction.opcode;
    body.check(rt, step, &ops)?;
    let Operand::R64(constant) = *body.operand(39) else { return Err("bad constant".into()) };
    let Operand::Type(clear) = *body.operand(31) else { return Err("missing awaiter reset".into()) };
    // cildec expands the signed byte operand of ldc.i4.s into an I32.
    if rt.ts.type_of_token(body.asm, clear)? != awaiter || body.il.locals.len() != 4
        || [9, 22, 37].iter().any(|&n| !matches!(body.operand(n), Operand::Var(2)))
        || [45, 53].iter().any(|&n| !matches!(body.operand(n), Operand::I32(-2))) {
        return Err("unexpected awaiter or terminal state".into());
    }
    for (local, expected) in body.il.locals.iter().zip([int, double, awaiter, exception]) {
        if rt.ts.type_of_sig(body.asm, local)? != expected { return Err("unexpected local type".into()); }
    }
    body.branches(&[(4, 26), (11, 37), (25, 59), (42, 52), (51, 59)])?;
    let [handler] = body.il.handlers.as_slice() else { return Err("expected one task handler".into()) };
    let HandlerKind::Catch(catch) = handler.kind else { return Err("unexpected task handler".into()) };
    if rt.ts.type_of_token(body.asm, catch)? != exception || handler.try_offset != body.offset(3)
        || handler.try_end() != body.offset(43) || handler.handler_offset != body.offset(43)
        || handler.handler_end() != body.offset(52) {
        return Err("unproved task exception path".into());
    }
    let pending = body.field(rt, 19, state, awaiter)?;
    for (field, ty, uses) in [
        (status, int, &[1, 16, 36, 46, 54][..]), (gate, task, &[6][..]),
        (build, builder, &[21, 48, 56][..]), (pending, awaiter, &[27, 30][..]),
    ] {
        for &at in uses {
            if body.field(rt, at, state, ty)? != field { return Err("mismatched task fields".into()); }
        }
    }
    body.call(rt, 7, task, "GetAwaiter", &[])?;
    body.call(rt, 10, awaiter, "get_IsCompleted", &[])?;
    body.call(rt, 24, builder, "AwaitUnsafeOnCompleted", &[awaiter, state])?;
    body.call(rt, 38, awaiter, "GetResult", &[])?;
    body.call(rt, 50, builder, "SetException", &[])?;
    body.call(rt, 58, builder, "SetResult", &[])?;
    Ok((constant, op, body.offset(38) + 1))
}
