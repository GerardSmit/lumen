//! Single-class closed modules. Resolve the constructor and property
//! identity once. All computations and accesses still come from the shared
//! bytecode, including reads before writes and the order of arguments.
use super::{closure, plain_parameters, standalone_field, storage_op, translate::ext, Chunk, JsLang};
use crate::ast::{Class, Expr, Function, MemberKind, Param, Pattern, PropKey, Stmt};
use crate::bytecode::Op;
use lumen_vm::{
    aot_abi::Shape,
    bytecode::{Op as V, jit::llvm::{Compiler, ManagedOp as M}},
};
#[cfg(feature = "aot-control")]
use lumen_vm::bytecode::jit::llvm::{ControlOp as C, ManagedBody};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

enum Layout {
    Field(String, Shape),
    #[cfg(feature = "aot-control")]
    Method(String, Rc<Function>),
}

fn layout(class: &Class) -> Result<Layout, String> {
    if class.superclass.is_some() || !class.decorators.is_empty() {
        return Err("unproved class base or decorator".into());
    }
    let mut field = None;
    let mut constructor = None;
    for member in &class.members {
        let PropKey::Ident(name) = &member.key else { return Err("computed or private class key".into()) };
        if member.is_static || member.value.is_some() || !member.decorators.is_empty()
            || name.starts_with('#') || name == "__proto__"
        {
            return Err("observable class initialization".into());
        }
        match member.kind {
            // TypeScript may preserve a field with no initializer.
            MemberKind::Field if member.func.is_none() && field.is_none() => field = Some(name.as_str()),
            MemberKind::Constructor if constructor.is_none() => {
                constructor = Some(member.func.as_ref().ok_or("missing constructor")?);
            }
            #[cfg(feature = "aot-control")]
            MemberKind::Method if class.members.len() == 1 => {
                let f = member.func.as_ref().ok_or("missing method")?;
                if !f.is_method || f.is_async || f.is_generator || f.is_arrow {
                    return Err("unsupported class method".into());
                }
                return Ok(Layout::Method(name.clone(), f.clone()));
            }
            _ => return Err("unproved class field, accessor or method".into()),
        }
    }
    let f = constructor.ok_or("missing field constructor")?;
    let [Param { pattern: Pattern::Ident(arg), default: None, rest: false }] = f.params.as_slice()
        else { return Err("expected one plain constructor parameter".into()) };
    let body = f.body();
    let [Stmt::Expr(Expr::Assign { op: "=", target, value })] = body.as_slice()
        else { return Err("constructor contains user code".into()) };
    let Expr::Member { obj, prop, optional: false } = &**target
        else { return Err("expected a direct field write".into()) };
    if !matches!(&**obj, Expr::This) || !matches!(&**value, Expr::Ident(n) if n == arg)
        || prop == "__proto__" || prop.starts_with('#') || field.is_some_and(|n| n != prop)
    {
        return Err("constructor must initialize its own numeric field".into());
    }
    // The property name lives in the constructor body. The caller holds
    // the same named key in its constant table. Keep the name owned.
    Ok(Layout::Field(prop.clone(), Shape::new(1, 1, 0).unwrap()))
}

fn declaration(stmt: &Stmt) -> &Stmt {
    if let Stmt::ExportDecl(s) = stmt { s } else { stmt }
}

/// Prove the shared interpreter's new/call/result window. The adapter
/// may replace it only when no other edge can enter in the middle.
pub(super) fn constructor(
    chunk: &Chunk, i: &lumen_vm::bytecode::Insn,
    code: &mut impl Iterator<Item = (usize, lumen_vm::bytecode::Insn)>,
    incoming: &BTreeSet<usize>, argc: usize,
) -> Result<(usize, usize), String> {
    let dst = i.a();
    let p = &closure(chunk).ok_or("missing JS constructor bytecode")?.proto;
    let (invoke, call) = code.next().ok_or("missing JS constructor call")?;
    let (next, copy) = code.next().ok_or("missing JS constructor result")?;
    if incoming.contains(&invoke) || incoming.contains(&next)
        || i.b() != argc || call.op() != Some(V::Call) || call.a() != dst + 1
        || call.b() != argc + 1 || call.c() != 2 || copy.op() != Some(V::Move)
        || copy.a() != dst || copy.b() != dst + 1
        || p.data.call_site(invoke) != Some(i.aux as usize)
        || !matches!(chunk.ops.get(i.aux as usize), Some(Op::New(n)) if *n as usize == argc)
    {
        return Err("unproved JS constructor argument window".into());
    }
    Ok((invoke, next))
}

pub(crate) fn lower(
    lang: &JsLang, function: &Rc<Function>, chunk: &Chunk, body: &[Stmt], compiler: &mut Compiler,
    #[cfg(feature = "aot-control")] units: &[(Rc<Function>, Rc<Chunk>)],
) -> Result<bool, String> {
    if !body.iter().any(|s| matches!(declaration(s), Stmt::ClassDecl(_))) {
        #[cfg(feature = "aot-map-lowering")]
        if chunk.ops.iter().any(|i| matches!(i, Op::New(_))) {
            super::number_map::lower(lang, function, chunk, body, compiler)?;
            return Ok(true);
        }
        return Ok(false);
    }
    let mut class = None;
    let mut selected = false;
    for stmt in body {
        match declaration(stmt) {
            Stmt::Empty => {}
            Stmt::ClassDecl(c) if class.is_none() => class = Some(c),
            Stmt::FuncDecl(f) if !selected && Rc::ptr_eq(f, function) => selected = true,
            _ => return Err("class binding requires a closed declaration-only module".into()),
        }
    }
    let class = class.ok_or("missing class declaration")?;
    let name = class.name.as_deref().ok_or("anonymous class")?;
    if !selected || function.name.as_deref() == Some(name) || !plain_parameters(chunk)
        || chunk.uses_this() || function.is_async || function.is_generator
    {
        return Err("unproved JS class entry".into());
    }
    let layout = layout(class)?;
    let p = &closure(chunk).ok_or("missing class entry bytecode")?.proto;
    let incoming: BTreeSet<_> = p.insns().filter_map(|(pc, i)| i.target(pc)).collect();
    let mut ops = BTreeMap::new();
    let mut code = p.insns();
    while let Some((pc, i)) = code.next() {
        let dst = i.a();
        let op = match i.opcode() {
            ext::LOAD_NAME if matches!(chunk.ops.get(i.aux as usize), Some(Op::LoadName(k, _))
                if chunk.names[*k as usize].as_ref() == name) => M::Class { dst },
            ext::NEW_PREP => {
                let argc = usize::from(matches!(layout, Layout::Field(..)));
                let (invoke, next) = constructor(chunk, &i, &mut code, &incoming, argc)?;
                match layout {
                    Layout::Field(_, shape) => {
                        ops.insert(invoke, M::SetField { base: dst, src: dst + 1, shape, field: 0 });
                        ops.insert(next, M::Initialized { base: dst });
                        M::Record { dst, class: Some(dst), shape }
                    }
                    #[cfg(feature = "aot-control")]
                    Layout::Method(..) => {
                        ops.insert(invoke, M::Alias { dst: dst + 1, src: dst });
                        C::Instance { dst, class: dst }.into()
                    }
                }
            }
            // The VM only takes the fast append path for two strings.
            // Every field in this layout is a double. Fall through to the
            // translated Add and SetField, which still check both operands.
            ext::APPEND_PROP if matches!(layout, Layout::Field(..))
                && matches!(chunk.ops.get(i.aux as usize), Some(Op::AppendProp(..))) =>
                M::Initialized { base: dst },
            _ if matches!(i.op(), Some(V::GetField | V::SetField)) => {
                let key = p.consts.get(i.k()).and_then(|v| standalone_field(chunk, v))
                    .ok_or("unknown class property")?;
                let base = i.b();
                match layout {
                    Layout::Field(ref field, shape) if field == key => {
                        if i.op() == Some(V::GetField) { M::GetField { dst, base, shape, field: 0 } }
                        else { M::SetField { base, shape, field: 0, src: dst } }
                    }
                    #[cfg(feature = "aot-control")]
                    Layout::Method(ref method, _) if method == key && i.op() == Some(V::GetField) =>
                        C::Member { dst, src: base, target: 1, window: false }.into(),
                    _ => return Err("property outside proven class layout".into()),
                }
            }
            #[cfg(feature = "aot-control")]
            ext::OP if matches!(chunk.ops.get(i.aux as usize), Some(Op::TailCall(_, true))) => {
                let Some(Op::TailCall(n, _)) = chunk.ops.get(i.aux as usize) else { unreachable!() };
                C::Call { dst, callee: dst + 1, args: (dst+2..dst+2+*n as usize).collect() }.into()
            }
            #[cfg(feature = "aot-control")]
            _ if i.op() == Some(V::Call) && i.b() > 0 && i.c() == 2 =>
                C::Call { dst, callee: dst, args: (dst + 1..dst + i.b()).collect() }.into(),
            _ => {
                if let Some(op) = storage_op(chunk, &i)? { ops.insert(pc, op); }
                continue;
            }
        };
        ops.insert(pc, op);
    }

    let params = 0..function.params.len();
    match layout {
        Layout::Field(..) => compiler.add_managed(lang, p, params, None, |pc, _| Ok(ops.remove(&pc)))?,
        #[cfg(feature = "aot-control")]
        Layout::Method(_, f) => {
            let (_, method) = units.iter().find(|(g, _)| Rc::ptr_eq(&f, g)).ok_or("missing class method bytecode")?;
            if !plain_parameters(method) || method.uses_this() || !method.funcs.is_empty() {
                return Err("receiver-dependent class method".into());
            }
            let mut caller = ManagedBody::new(p, params);
            caller.ops = ops;
            let callee = &closure(method).ok_or("untranslated class method")?.proto;
            let mut target = ManagedBody::new(callee, 0..f.params.len());
            for (pc, i) in callee.insns() {
                if let Some(op) = storage_op(method, &i)? { target.ops.insert(pc, op); }
            }
            compiler.add_control(lang, &[caller, target], 0)?;
        }
    }
    Ok(true)
}
