//! Closed, fresh Map and Set instances with binary64 keys. Method calls
//! consume the original receiver and argument registers, in source order.
use super::{class, closure, declared_functions, plain_parameters, standalone_field, storage_op, translate::ext, Chunk, JsLang};
use crate::ast::{Function, Stmt};
use crate::bytecode::Op;
use lumen_vm::bytecode::{Op as V, jit::llvm::{Compiler, ManagedOp as M, MapMethod as Method, MapOp as N}};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

pub(super) fn lower(
    lang: &JsLang, function: &Rc<Function>, chunk: &Chunk, body: &[Stmt], compiler: &mut Compiler,
) -> Result<(), String> {
    let names = declared_functions(body, |f| Ok(Rc::ptr_eq(f, function)))?;
    if names.contains_key("Map") || names.contains_key("Set") || !names.values().any(|&v| v)
        || !plain_parameters(chunk) || chunk.uses_this() || function.is_async || function.is_generator
        || !chunk.funcs.is_empty() || !chunk.cap_inits.is_empty()
    {
        return Err("unproved JS collection binding".into());
    }
    let p = &closure(chunk).ok_or("missing JS collection bytecode")?.proto;
    let branches: BTreeSet<_> = p.insns().filter_map(|(pc, i)| i.target(pc)).collect();
    let mut ops = BTreeMap::new();
    let mut code = p.insns();
    // One static slot per possible insertion. The shared storage proof
    // excludes loops. Repeated keys can only decrease this upper bound.
    let mut capacity = 0;
    while let Some((pc, i)) = code.next() {
        let dst = i.a();
        let op = match i.opcode() {
            ext::LOAD_NAME => {
                let Some(Op::LoadName(k, _)) = chunk.ops.get(i.aux as usize)
                    else { return Err("unsupported capture in JS collection".into()) };
                let set = match chunk.names[*k as usize].as_ref() {
                    "Map" => false,
                    "Set" => true,
                    name => return Err(format!("unresolved JS collection binding {name}")),
                };
                N::Class { dst, set }
            }
            ext::NEW_PREP => {
                let (invoke, next) = class::constructor(chunk, &i, &mut code, &branches, 0)?;
                ops.insert(invoke, M::Alias { dst: dst + 1, src: dst });
                ops.insert(next, M::Alias { dst, src: dst + 1 });
                N::New { dst, class: Some(dst), capacity: 0 }
            }
            _ if i.op() == Some(V::GetField) => {
                let key = p.consts.get(i.k()).and_then(|v| standalone_field(chunk, v))
                    .ok_or("unresolved collection key")?;
                if key == "size" {
                    N::Size { dst, base: i.b() }
                } else {
                    let method = match key {
                        "set" => Method::Set,
                        "add" => Method::Add,
                        "get" => Method::Get,
                        "has" => Method::Has,
                        _ => return Err(format!("unsupported collection member {key}")),
                    };
                    if matches!(method, Method::Set | Method::Add) { capacity += 1; }
                    N::Member { dst, receiver: Some(i.b()), method }
                }
            }
            _ if i.op() == Some(V::Call) => {
                let Some(Op::CallWithThis(n)) = p.data.call_site(pc).and_then(|at| chunk.ops.get(at))
                    else { return Err("expected a direct JS collection method".into()) };
                if i.b() != *n as usize + 1 || i.c() != 2 {
                    return Err("invalid JS collection call window".into());
                }
                N::Invoke { callee: dst, count: *n as usize, js: true, out: Some(dst) }
            }
            ext::OP if matches!(chunk.ops.get(i.aux as usize), Some(Op::TailCall(_, true))) => {
                let Some(Op::TailCall(n, _)) = chunk.ops.get(i.aux as usize) else { unreachable!() };
                N::Invoke { callee: dst + 1, count: *n as usize, js: true, out: Some(dst) }
            }
            _ => {
                if let Some(op) = storage_op(chunk, &i)? { ops.insert(pc, op); }
                continue;
            }
        };
        ops.insert(pc, op.into());
    }
    for op in ops.values_mut() {
        if let M::NumberMap(N::New { capacity: limit, .. }) = op { *limit = capacity; }
    }
    compiler.add_managed(lang, p, 0..function.params.len(), None, |pc, _| Ok(ops.remove(&pc)))
}
