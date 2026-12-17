//! Lexical proofs for local Lua method tables and protected calls.
use super::{bc, extops, Op, Proto, Runtime, Value};
use crate::ast::{BinOp, Block, Expr, ExprKind as E, FuncBody, IfArm, Stat as S, UpvalSource};
use bc::jit::llvm::CaughtReturn;

fn one(expressions: &[Expr]) -> Result<&Expr, String> {
    let [expr] = expressions else { return Err("expected one Lua value".into()) };
    Ok(expr)
}

fn arm(statement: &S) -> Result<(&Expr, &Block), String> {
    let S::If { conds, else_: None } = statement else { return Err("expected protected Lua branch".into()) };
    let [IfArm { bind: None, cond, block }] = conds.as_slice() else { return Err("unproved Lua condition".into()) };
    Ok((cond, block))
}

/// Only the success boolean is visible. The closed module cannot replace
/// pcall or error, the protected function cannot yield, and no error
/// message, stack trace or handler-local state can escape.
pub(super) fn protected(module: &FuncBody, proto: &Proto<Runtime>) -> Result<Option<CaughtReturn>, String> {
    let [S::LocalFunction { id, func }, S::Return { exprs, .. }] = module.body.stats.as_slice()
        else { return Ok(None) };
    let [S::Local { ids, exprs: values, .. }, check, failure] = func.body.stats.as_slice()
        else { return Ok(None) };
    let [ok] = ids.as_slice() else { return Ok(None) };
    let E::Call(name, args) = &one(values)?.kind else { return Ok(None) };
    if !matches!(&name.kind, E::Global(n) if n.as_ref() == "pcall") { return Ok(None); }
    if module.locals[*id as usize].name.as_ref() != &*proto.name
        || !matches!(one(exprs)?.kind, E::Local(local) if local == *id)
        || func.vararg || !func.upvals.is_empty() || func.params.len() != usize::from(proto.nparams)
    {
        return Err("unexpected Lua protected entry".into());
    }
    let E::Function(inner) = &one(args)?.kind else { return Err("pcall requires a local function".into()) };
    let [guard] = inner.body.stats.as_slice() else { return Err("unexpected protected operation".into()) };
    if !inner.params.is_empty() || inner.vararg || inner.upvals.len() != 1 {
        return Err("expected a single protected Lua capture".into());
    }
    let (condition, raised) = arm(guard)?;
    let E::Bin(op, lhs, rhs) = &condition.kind else { return Err("expected Lua comparison".into()) };
    let E::Upval(index) = lhs.kind else { return Err("expected captured Lua argument".into()) };
    let Some((_, UpvalSource::Local(id))) = inner.upvals.get(index as usize)
        else { return Err("unresolved protected capture".into()) };
    let argument = |id| func.params.iter().position(|&n| n == id).ok_or("expected a Lua parameter");
    let test = argument(*id)?;
    let E::Num(limit) = rhs.kind else { return Err("expected numeric Lua limit".into()) };
    let branch = match op {
        BinOp::Lt => Op::JumpIfLt, BinOp::Le => Op::JumpIfLe, BinOp::Gt => Op::JumpIfGt,
        BinOp::Ge => Op::JumpIfGe, BinOp::Eq => Op::JumpIfEq,
        _ => return Err("unsupported Lua exception comparison".into()),
    };
    let [S::Expr(raise)] = raised.stats.as_slice() else { return Err("expected one Lua error".into()) };
    let E::Call(error, payload) = &raise.kind else { return Err("expected direct Lua error".into()) };
    if !matches!(&error.kind, E::Global(n) if n.as_ref() == "error") {
        return Err("unproved Lua error binding".into());
    }
    let E::Str(message) = &one(payload)?.kind else { return Err("expected a literal Lua error".into()) };
    let (value, success) = arm(check)?;
    if !matches!(value.kind, E::Local(t) if t == *ok) { return Err("expected the pcall success flag".into()); }
    let [normal] = success.stats.as_slice() else { return Err("unexpected Lua success path".into()) };
    let result = |statement: &S| -> Result<usize, String> {
        let S::Return { exprs, .. } = statement else { return Err("expected Lua return".into()) };
        let E::Local(id) = one(exprs)?.kind else { return Err("expected Lua return argument".into()) };
        Ok(argument(id)?)
    };
    Ok(Some(CaughtReturn { test, branch, limit, success: result(normal)?, caught: result(failure)?,
        line: raise.line, message: Some((lumen_vm::aot_abi::BYTES, message.to_vec())) }))
}

impl Runtime {
    /// A single fresh table may receive and immediately invoke one
    /// method. Prove the write and read use the same local, closure and
    /// literal key. No metatable or intervening user code can observe it.
    pub(super) fn lexical_call(p: &Proto<Runtime>) -> Result<[bc::jit::llvm::ManagedBody<'_, Runtime>; 2], String> {
        use bc::jit::llvm::{ControlOp as C, ManagedBody, ManagedOp as M};
        if !p.insns().any(|(_, i)| i.opcode() == extops::NEW_TABLE) {
            return ManagedBody::lexical_pair(p, 0, false, |_, _| Ok(None));
        }
        let mut code = p.insns().filter(|(_, i)| !matches!(i.op(), Some(Op::Capture | Op::Nop)));
        let (Some((_, new)), Some((_, make)), Some((save, put)), Some((get, lookup))) =
            (code.next(), code.next(), code.next(), code.next()) else { return Err("missing Lua method".into()) };
        let table = new.a();
        if new.opcode() != extops::NEW_TABLE || table < usize::from(p.nparams)
            || make.op() != Some(Op::NewClosure) || make.a() <= table
            || put.op() != Some(Op::SetField) || put.a() != make.a() || put.b() != table
            || lookup.op() != Some(Op::Method) || lookup.b() != table || lookup.a() <= table
            || lookup.k() != put.k() || !matches!(p.consts.get(put.k()), Some(Value::Str(_)))
        {
            return Err("unproved Lua method key or receiver".into());
        }
        let base = lookup.a();
        let mut called = false;
        for (_, i) in code {
            match i.op() {
                Some(Op::Move) if !called && i.a() > base + 1 && i.b() < usize::from(p.nparams) => {}
                Some(Op::Call | Op::TailCall) if !called && i.a() == base && i.b() >= 2 => called = true,
                Some(Op::Return) if called => {}
                _ => return Err("Lua receiver may escape or be modified".into()),
            }
        }
        if !called { return Err("uninvoked Lua method".into()); }
        let [mut entry, mut method] = ManagedBody::lexical_pair(p, 0, false, |outer, i| {
            Ok((std::ptr::eq(p, outer) && i.opcode() == extops::NEW_TABLE)
                .then(|| C::Metadata { dst: table }.into()))
        })?;
        // R0 is the implicit receiver. Reads in the body remain unbound
        // and are rejected by the shared scalar proof.
        if method.params.is_empty() { return Err("missing Lua self parameter".into()); }
        method.params.start = 1;
        entry.ops.insert(save, M::Alias { dst: table, src: put.a() });
        entry.ops.insert(get, C::Method { dst: base, src: table }.into());
        Ok([entry, method])
    }
}
