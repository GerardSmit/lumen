//! Recover call targets and activation cells from the same functions, chunks
//! and name indices used by the shared interpreter. No source pattern matching.
use super::{closure, fixed_parameters, managed_body, storage_op, translate::ext, Chunk, JsLang};
use crate::ast::{Function, Stmt};
use crate::bytecode::{CapInit, Op};
use lumen_vm::bytecode::{
    jit::llvm::{Compiler, ControlOp as C, ManagedBody}, Op as VmOp,
};
use std::rc::Rc;

type Unit = (Rc<Function>, Rc<Chunk>);

fn cells(chunk: &Chunk) -> Result<Vec<(usize, &str)>, String> {
    let mut result = Vec::new();
    for init in &chunk.cap_inits {
        let CapInit::Param(index, name) = init else {
            return Err("only parameter cells have a proven initial value".into());
        };
        if result.iter().any(|&(_, old)| old == name.as_ref()) {
            return Err("duplicate capture name".into());
        }
        result.push((usize::from(*index), name.as_ref()));
    }
    Ok(result)
}

pub(crate) fn managed_unit(
    lang: &JsLang, units: &[Unit], body: &[Stmt], compiler: &mut Compiler,
) -> Result<(), String> {
    let mut selected = units.iter().enumerate().filter(|(_, (_, c))| {
        closure(c).is_some_and(|entry| compiler.wants_function(&entry.proto.name))
    });
    let Some((root, (function, entry))) = selected.next() else { return Ok(()) };
    if selected.next().is_some() { return Err("ambiguous JS managed export".into()); }
    if super::class::lower(lang, function, entry, body, compiler, units)? { return Ok(()); }
    if !entry.ops.iter().any(|op| matches!(op, Op::PushHandler(_) | Op::Throw | Op::MakeClosure(..)
        | Op::Call(_) | Op::CallWithThis(_) | Op::TailCall(..))) {
        return managed_body(lang, entry, function.params.len(), compiler);
    }
    let identity = |f: &Rc<Function>| {
        units.iter().position(|(g, _)| Rc::ptr_eq(f, g))
            .ok_or_else(|| "missing bytecode for closed JS function".to_owned())
    };
    let declared = super::declared_functions(body, identity)?;
    if !declared.values().any(|&n| n == root) { return Err("nested function cannot be an entry".into()); }
    let mut parent = vec![None; units.len()];
    let mut bindings = Vec::new();
    for (n, (f, c)) in units.iter().enumerate() {
        if !fixed_parameters(c) || c.uses_this() || c.env_this || f.is_async || f.is_generator || f.is_method {
            return Err("managed calls require fixed synchronous parameters without a receiver".into());
        }
        bindings.push(cells(c)?);
        for child in &c.funcs {
            let at = identity(child)?;
            if parent[at].replace(n).is_some() { return Err("ambiguous JS capture environment".into()); }
        }
    }
    let mut bodies = Vec::new();
    for (n, (func, chunk)) in units.iter().enumerate() {
        let p = &closure(chunk).ok_or("missing shared JS function")?.proto;
        let mut plan = ManagedBody::new(p, 0..func.params.len());
        let outer = parent[n].map_or(&[][..], |index| bindings[index].as_slice());
        plan.outer_cells = outer.len();
        plan.cells = bindings[n].iter().map(|&(i, _)| i).collect();
        // Direct factories use the owning result ABI. The common emitter
        // checks every reachable return, including branches through finally.
        plan.owned_result = chunk.ops.windows(2)
            .any(|pair| matches!(pair, [Op::MakeClosure(..), Op::Return]));
        for (pc, i) in p.insns() {
            let dst = i.a();
            let at = || chunk.ops.get(i.aux as usize);
            let name = |k: u32| -> &str { &chunk.names[k as usize] };
            let field = |key: u32, enclosing: bool| {
                let names = if enclosing { outer } else { bindings[n].as_slice() };
                names.iter().position(|&(_, v)| v == name(key))
                    .ok_or_else(|| format!("unresolved JS cell {}", name(key)))
            };
            let direct = |dst, key| -> Result<C, String> {
                let name = name(key);
                if outer.iter().any(|&(_, s)| s == name) {
                    return Err(format!("captured {name} cannot be called as a global"));
                }
                let &target = declared.get(name).ok_or_else(|| format!("unresolved JS function {name}"))?;
                Ok(C::Function { dst, target })
            };
            let op = match i.opcode() {
                ext::OP_EXIT if matches!(at(), Some(Op::Throw)) => C::Throw { src: dst },
                ext::LOAD_NAME_CALL | ext::LOAD_NAME => match at() {
                    Some(Op::LoadCap(k)) => C::Read { dst, outer: false, field: field(*k, false)? },
                    Some(Op::LoadName(k, _)) if outer.iter().any(|&(_, s)| s == name(*k)) => {
                        C::Read { dst, outer: true, field: field(*k, true)? }
                    }
                    Some(Op::LoadName(k, _)) => direct(dst, *k)?,
                    Some(Op::LoadNameForCall(k, _)) => direct(dst + 1, *k)?,
                    _ => return Err(format!("unresolved JS read at pc {pc}")),
                },
                ext::STORE_NAME => match at() {
                    Some(Op::StoreCap(k)) => C::Write { src: dst, outer: false, field: field(*k, false)? },
                    Some(Op::StoreNameCached(k, _)) => C::Write { src: dst, outer: true, field: field(*k, true)? },
                    _ => return Err("unproven managed JS assignment".into()),
                },
                ext::OP_LEAF if matches!(at(), Some(Op::MakeClosure(..))) => {
                    let Some(Op::MakeClosure(index, _)) = at() else { unreachable!() };
                    C::Closure { dst, target: identity(&chunk.funcs[*index as usize])? }
                }
                ext::OP if matches!(at(), Some(Op::TailCall(..))) => {
                    let Some(Op::TailCall(count, has_this)) = at() else { unreachable!() };
                    let callee = dst + usize::from(*has_this);
                    let first = callee + 1;
                    C::Call { dst, callee, args: (first..first + *count as usize).collect() }
                }
                _ if i.op() == Some(VmOp::Call) && i.b() != 0 && i.c() == 2 => {
                    C::Call { dst, callee: dst, args: (dst+1..dst+i.b()).collect() }
                }
                _ => {
                    if let Some(op) = storage_op(chunk, &i)? { plan.ops.insert(pc, op); }
                    continue;
                }
            };
            plan.ops.insert(pc, op.into());
        }
        bodies.push(plan);
    }
    compiler.add_control(lang, &bodies, root)
}
