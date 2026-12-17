//! Evidence supplied by the CIL frontend for closed numeric LLVM exports.
//! Resolve method objects by identity, not spelling. Only bytes described
//! by a reference-free value layout can cross the C boundary.
mod exact;
#[cfg(feature = "aot-dynamic")]
pub(crate) mod dynamic;
#[cfg(any(feature = "aot-map-lowering", feature = "aot-list-lowering"))]
mod collection;
#[cfg(feature = "aot-list-lowering")]
mod list;
#[cfg(feature = "aot-map-lowering")]
mod number_map;
#[cfg(any(feature = "aot-control", feature = "aot-suspension"))]
mod protocol;
#[cfg(feature = "aot-control")]
mod control;
#[cfg(feature = "aot-suspension")]
mod task;

use crate::extops;
use crate::heap::{payload, ObjData};
use crate::metadata::{AsmId, SigType};
use crate::types::{MethodId, MethodImpl, Store, TypeId, TypeKind};
use crate::{Runtime, Value};
use lumen_codegen::Type;
use lumen_vm::bytecode::jit::llvm::{Compiler, Kernel, KernelOp, KernelType};
use lumen_vm::bytecode::{Insn, Op, Proto};
use std::collections::{BTreeMap, HashMap, HashSet};

fn storage(s: Store) -> Result<Type, String> {
    match s {
        Store::I4 => Ok(Type::I32),
        Store::I8 => Ok(Type::I64),
        Store::R4 => Ok(Type::F32),
        Store::R8 => Ok(Type::F64),
        _ => Err(format!("storage {s:?} requires a managed or target-specific layout")),
    }
}

fn scalar(t: &SigType) -> Option<Type> {
    storage(crate::translate::facts::scalar_store(t)?).ok()
}

fn size(rt: &mut Runtime, t: TypeId) -> Result<u32, String> {
    rt.ts.ensure_layout(t)?;
    let td = rt.ts.ty(t);
    if !td.mt.ref_offsets().is_empty() {
        return Err(format!("{} contains managed references", td.name));
    }
    Ok(td.obj.size.get())
}

fn fields(rt: &mut Runtime, t: TypeId) -> Result<Vec<Type>, String> {
    rt.ts.numeric_fields(t)?.into_iter().map(storage).collect()
}

fn parameter(rt: &mut Runtime, asm: AsmId, ty: &SigType) -> Result<KernelType, String> {
    if let Some(t) = scalar(ty) {
        return Ok(KernelType::Scalar(t));
    }
    let (inner, borrowed) = match ty {
        SigType::ByRef(t) => (&**t, true),
        SigType::ValueType(_) | SigType::Type(_) | SigType::GenericInst { value_type: true, .. } => (ty, false),
        _ => return Err(format!("{ty:?} needs a managed runtime or an explicit record binding")),
    };
    let t = rt.ts.type_of_sig(asm, inner)?;
    let lanes = fields(rt, t)?;
    Ok(if borrowed { KernelType::Borrow(lanes) } else { KernelType::Value(lanes) })
}

fn memory(rt: &mut Runtime, i: &Insn) -> Result<Option<KernelOp>, String> {
    use extops::*;
    let a = i.aux;
    Ok(Some(match i.opcode() {
        FRAME if a & FRAME_HEAP == 0 => KernelOp::Frame(size(rt, TypeId(a))?),
        FRAME_END if a & FRAME_TRIM == 0 => KernelOp::EndFrame,
        LEA => KernelOp::Address(a),
        ADDR | STFLD | LDFLD => {
            let (offset, store, indirect) = crate::objects::field_parts(a);
            if !indirect {
                return Err("a managed object field needs a record binding or the runtime".into());
            }
            match i.opcode() {
                ADDR => KernelOp::Address(offset as u32),
                LDFLD => KernelOp::Load(storage(store)?, offset as u32),
                _ => KernelOp::Store(storage(store)?, offset as u32),
            }
        }
        LDIND | STIND if a <= u8::MAX as u32 => {
            let ty = storage(Store::from_u8(a as u8))?;
            if i.opcode() == LDIND { KernelOp::Load(ty, 0) } else { KernelOp::Store(ty, 0) }
        }
        TAKE | COPY if a & (BLOCK | ELEMS) == 0 => KernelOp::Copy(size(rt, TypeId(a))?),
        ZERO if a & (BLOCK | ELEMS) == 0 => KernelOp::Zero(size(rt, TypeId(a))?),
        RETV => KernelOp::ReturnValue(size(rt, TypeId(a))?),
        NULLCHK => KernelOp::NonNull,
        _ => return Ok(None),
    }))
}

fn direct(v: &Value) -> Option<MethodId> {
    let Value::Func(g) = v else { return None };
    // SAFETY: the prototype holds a counted reference to this immutable function.
    match unsafe { payload(g).data() } {
        ObjData::Method(method) => Some(method.method),
        _ => None,
    }
}

#[cfg(any(feature = "aot-control", feature = "aot-suspension", feature = "aot-fnptr"))]
fn plain_il(rt: &Runtime, id: MethodId) -> Result<(AsmId, crate::metadata::IlBody), String> {
    use crate::metadata::IlBody;
    let md = rt.ts.method(id);
    md.check_sig()?;
    if md.imp != MethodImpl::Il || md.inst.is_some() || md.impl_flags & 0x20 != 0
        || md.sig().vararg || md.sig().unmanaged || md.sig().generic_arity != 0
    {
        return Err("unavailable IL".into());
    }
    let il = IlBody::decode(rt.ts.universe.get(md.asm), md.rid)?.ok_or("missing IL")?;
    Ok((md.asm, il))
}

#[cfg(feature = "aot-fnptr")]
fn exact_pointers(rt: &Runtime, proto: &Proto<Runtime>) -> Result<BTreeMap<u32, usize>, String> {
    use cildec::{OpCode, Operand};
    let mut sites = BTreeMap::new();
    if !proto.insns().any(|(_, i)| i.opcode() == extops::FNPTR) {
        return Ok(sites);
    }
    let (asm, body) = plain_il(rt, proto.data.method)?;
    for ins in &body.insns {
        if ins.instruction.opcode != OpCode::Calli { continue; }
        let Operand::Sig(token) = ins.instruction.operand else { return Err("invalid calli operand".into()); };
        let sig = rt.ts.universe.get(asm).standalone_sig(token)?;
        if !ins.prefixes.is_empty() || sig.has_this || sig.vararg || sig.unmanaged || sig.generic_arity != 0
            || !sig.vararg_params.is_empty() || !matches!(sig.ret, SigType::I4)
            || sig.params.iter().any(|ty| !matches!(ty, SigType::I4))
        {
            return Err("expected a static managed int32 function pointer signature".into());
        }
        sites.insert(ins.first_offset, sig.params.len());
    }
    Ok(sites)
}

#[cfg(feature = "aot-output")]
fn write_line(rt: &mut Runtime, value: &Value) -> Result<bool, String> {
    if let Some(target) = direct(value) {
        let md = rt.ts.method(target);
        md.check_sig()?;
        return Ok(rt.ts.is_framework(md.asm) && rt.ts.ty(md.owner).name.as_ref() == "System.Console"
            && md.name == "WriteLine" && md.is_static() && md.inst.is_none()
            && !md.sig().has_this && !md.sig().vararg && !md.sig().unmanaged && md.sig().generic_arity == 0
            && matches!(md.sig().params.as_slice(), [SigType::I4]) && matches!(md.sig().ret, SigType::Void));
    }
    Ok(matches!(value, Value::Func(_)) && rt.icall_value("System.Console::WriteLine(i4)")
        .is_some_and(|known| known.identity() == value.identity()))
}

#[derive(Default)]
struct Graph {
    hosted: bool,
    #[cfg(feature = "aot-output")]
    output: Option<KernelOp>,
    bodies: Vec<Kernel<Runtime>>,
    ids: HashMap<MethodId, usize>,
    active: HashSet<MethodId>,
}

impl Graph {
    fn add(
        &mut self,
        rt: &mut Runtime,
        method: MethodId,
        root: Option<Proto<Runtime>>,
    ) -> Result<usize, String> {
        // The prototype records the IL definition. Keep the exact method
        // descriptor as the graph key, including both sets of type arguments.
        if !self.active.insert(method) {
            return Err(format!("recursive call to {} requires the runtime", rt.ts.method_name(method)));
        }
        if self.active.len() > 64 || self.bodies.len() + self.active.len() > 256 {
            return Err("standalone call graph exceeds 64 levels or 256 methods".into());
        }
        check_body(rt, method, false, root.is_none())?;
        let sig = exact::signature(rt, method)?;
        #[cfg(feature = "aot-output")]
        let ignore_args = self.output.is_some() && root.is_some() && !sig.has_this
            && matches!(sig.ret, SigType::Void)
            && matches!(sig.params.as_slice(), [SigType::SzArray(item)] if matches!(**item, SigType::String));
        let proto = match root {
            Some(p) => p,
            None => exact::body(rt, method, &sig)?,
        };
        if self.hosted && (proto.code.len() > 512 || self.active.len() + self.bodies.len() > 16
            || rt.ts.method(method).impl_flags & 0x40 != 0
            || proto.insns().any(|(pc, i)| i.target(pc).is_some_and(|target| target <= pc)))
        {
            return Err("callee needs a managed frame or loop poll".into());
        }
        if !proto.data.eh.regions.is_empty() || !proto.data.lookups.is_empty() {
            return Err("exception handlers and generic lookups require the runtime".into());
        }
        let md = rt.ts.method(method);
        let (asm, owner) = (md.asm, md.owner);
        let no_inline = md.impl_flags & (0x08 | 0x40) != 0;
        let mut params = Vec::new();
        if sig.has_this {
            params.push(KernelType::Borrow(fields(rt, owner)?));
        }
        #[cfg(feature = "aot-output")]
        if self.output.is_some() && rt.ts.ty(owner).cctor.is_some() {
            return Err("output requires a method without class initialization".into());
        }
        for ty in &sig.params {
            #[cfg(feature = "aot-output")]
            if ignore_args {
                params.push(KernelType::Unused);
                continue;
            }
            params.push(parameter(rt, asm, ty)?);
        }
        let result = if sig.returns_value() { Some(parameter(rt, asm, &sig.ret)?) } else { None };
        let mut ops = BTreeMap::new();
        #[cfg(feature = "aot-fnptr")]
        let sites = if self.hosted { BTreeMap::new() } else { exact_pointers(rt, &proto)? };
        for (pc, i) in proto.insns() {
            let target = match i.opcode() {
                #[cfg(feature = "aot-fnptr")]
                extops::LDFTN if !self.hosted && i.b() == usize::from(crate::delegates::LDFTN_METHOD) => {
                    let target = MethodId(i.aux);
                    let md = rt.ts.method(target);
                    md.check_sig()?;
                    if !md.is_static() || md.sig().has_this || md.inst.is_some()
                        || !matches!(md.sig().ret, SigType::I4)
                        || md.sig().params.iter().any(|t| !matches!(t, SigType::I4))
                        || rt.ts.ty(md.owner).cctor.is_some()
                    {
                        return Err("expected a static int32 function pointer target".into());
                    }
                    target
                }
                #[cfg(feature = "aot-fnptr")]
                extops::FNPTR if !self.hosted && i.c() == 0 && i.aux == 0 => {
                    let &arity = sites.get(&proto.line_at(pc)).ok_or("unresolved calli signature")?;
                    ops.insert(pc, KernelOp::ResolveI32 { arity });
                    continue;
                }
                _ if i.is_ext() => {
                    if let Some(op) = memory(rt, &i).map_err(|why| format!("{} pc {pc}: {why}", proto.name))? {
                        ops.insert(pc, op);
                    }
                    continue;
                }
                _ => {
                    let k = match i.op() {
                        Some(Op::LoadK) => i.du(),
                        Some(Op::LoadKX) => i.aux as usize,
                        _ => continue,
                    };
                    #[cfg(feature = "aot-output")]
                    if let Some(output) = self.output {
                        if write_line(rt, &proto.consts[k])? {
                            ops.insert(pc, output);
                            continue;
                        }
                    }
                    let Some(target) = direct(&proto.consts[k]) else { continue };
                    target
                }
            };
            let id = if let Some(&id) = self.ids.get(&target) {
                id
            } else {
                if self.active.contains(&target) {
                    return Err(format!("recursive call in {} at pc {pc} requires the runtime", proto.name));
                }
                if self.hosted && !crate::jit::llvm_application(rt, rt.ts.method(target).asm) {
                    return Err("external managed call".into());
                }
                self.add(rt, target, None)?
            };
            #[cfg(feature = "aot-fnptr")]
            if i.opcode() == extops::LDFTN {
                ops.insert(pc, KernelOp::FunctionPointer(id));
                continue;
            }
            ops.insert(pc, KernelOp::Target(id));
        }
        let id = self.bodies.len();
        self.active.remove(&method);
        self.ids.insert(method, id);
        self.bodies.push(Kernel { proto: proto.into(), params, result, ops, no_inline });
        Ok(id)
    }
}

pub(crate) fn eligible_export(rt: &mut Runtime, m: MethodId, compiler: &Compiler) -> Result<(), String> {
    #[cfg(feature = "aot-lowering")]
    if compiler.guarded() {
        return eligible_body(rt, m, true);
    }
    let _ = compiler;
    eligible(rt, m)
}

pub(crate) fn eligible(rt: &mut Runtime, m: MethodId) -> Result<(), String> {
    eligible_body(rt, m, false)
}

fn eligible_body(rt: &mut Runtime, m: MethodId, guarded: bool) -> Result<(), String> {
    check_body(rt, m, guarded, false)
}

fn check_body(rt: &mut Runtime, m: MethodId, guarded: bool, direct: bool) -> Result<(), String> {
    // A verified UnsafeAccessor has a generated body. It undergoes the
    // same signature, layout and call-graph checks as an ordinary method.
    let md = rt.ts.method(m);
    let has_body = match md.imp {
        MethodImpl::Il => true,
        MethodImpl::NoBody => {
            let (asm, rid) = (md.asm, md.rid);
            crate::translate::accessor_candidate(&mut rt.ts, asm, rid)
        }
        _ => false,
    };
    let md = rt.ts.method(m);
    md.check_sig()?;
    let owner = rt.ts.ty(md.owner);
    let needs_context = if md.inst.is_some() {
        // Only a direct edge can supply a method instantiation. The graph
        // validates each signature and its constraints before translation.
        !direct
    } else {
        md.sig().generic_arity != 0 || owner.generic_params != 0
    };
    if !has_body || md.impl_flags & 0x20 != 0 || md.sig().vararg
        || md.sig().unmanaged || needs_context || crate::async_rt::is_async(rt, m)
    {
        return Err(format!("{}::{} requires a managed call", owner.name, md.name));
    }
    if !guarded && owner.cctor.is_some() && !rt.ts.initialises_lazily(md.owner) {
        return Err(format!("{} requires class initialization", owner.name));
    }
    Ok(())
}

/// Exact, scalar instantiations need no dictionary or runtime layout.
/// Resolve IL metadata tokens before supplying any symbolic target to the
/// shared numeric compiler. Reject open arguments and hidden receivers.
fn closed_numeric(rt: &mut Runtime, compiler: &mut Compiler, root: Proto<Runtime>) -> Result<(), String> {
    use lumen_vm::bytecode::jit::llvm::{NumericBody, NumericTarget};

    let mut protos = vec![root];
    let mut ids = HashMap::from([(protos[0].data.method, 0usize)]);
    let mut bindings = Vec::new();
    let mut at = 0;
    while at < protos.len() {
        let p = &protos[at];
        if !p.data.lookups.is_empty() || !p.data.eh.regions.is_empty() {
            return Err("exception handlers and generic lookups require the runtime".into());
        }
        let mut refs = Vec::new();
        for (pc, i) in p.insns() {
            if i.op() == Some(Op::TailCall) && i.c() != 0 {
                return Err("pinned tail call requires the runtime".into());
            }
            let k = match i.op() {
                Some(Op::LoadK) => i.du(),
                Some(Op::LoadKX) => i.aux as usize,
                _ => continue,
            };
            if let Some(method) = direct(&p.consts[k]) {
                refs.push((pc, i.a(), method));
            }
        }
        for &(_, _, method) in &refs {
            if ids.contains_key(&method) {
                continue;
            }
            if ids.len() == 256 {
                return Err("numeric IL graph exceeds 256 methods".into());
            }
            check_body(rt, method, false, true)?;
            let md = rt.ts.method(method);
            let owner = rt.ts.ty(md.owner);
            if !md.is_static() || md.sig().has_this || owner.cctor.is_some() {
                return Err(format!("{}::{} requires a managed call", owner.name, md.name));
            }
            // The common exact-instantiation proof checks every method
            // and declaring-type argument, even those absent from the ABI.
            // Only the substituted public lanes have to be doubles.
            let sig = exact::signature(rt, method)?;
            if !sig.params.iter().chain(std::iter::once(&sig.ret)).all(|ty| matches!(ty, SigType::R8)) {
                return Err("numeric IL graph requires exact double signatures".into());
            }
            let body = exact::body(rt, method, &sig)?;
            ids.insert(method, protos.len());
            protos.push(body);
        }
        bindings.push(refs);
        at += 1;
    }
    let mut graph = Vec::new();
    // Distinct MethodSpecs can have the same display name (and can
    // share the translated method definition). Use the exact graph slot.
    let key = |n: usize| format!("method#{n}");
    for (index, (p, refs)) in protos.iter().zip(bindings).enumerate() {
        let mut body = NumericBody::new(p, 0..usize::from(p.nparams));
        body.binding = Some(key(index));
        body.private = index != 0;
        for (pc, dst, target) in refs {
            body.bind(pc, dst, NumericTarget::Function(key(ids[&target])));
        }
        graph.push(body);
    }
    compiler.add_numeric(rt, &graph)?;
    Ok(())
}

pub(crate) fn export(rt: &mut Runtime, compiler: &mut Compiler, p: Proto<Runtime>) -> Result<(), String> {
    #[cfg(feature = "aot-lowering")]
    if compiler.managed() {
        return managed(rt, compiler, &p);
    }
    #[cfg(feature = "aot-lowering")]
    if compiler.guarded() {
        return guarded(rt, compiler, &p);
    }
    #[cfg(feature = "aot-output")]
    if let Some(output) = compiler.output_binding() {
        let mut graph = Graph { output: Some(output), ..Graph::default() };
        graph.add(rt, p.data.method, Some(p))?;
        return compiler.add_kernel(rt, &graph.bodies);
    }
    if compiler.closed_numeric() {
        return closed_numeric(rt, compiler, p);
    }
    let sig = rt.ts.method(p.data.method).sig();
    if sig.params.iter().all(|ty| scalar(ty).is_some()) && scalar(&sig.ret).is_some()
        && !p.insns().any(|(_, i)| matches!(i.op(), Some(Op::Call | Op::TailCall)) || i.opcode() == extops::FRAME)
    {
        return compiler.add(rt, &p);
    }
    let mut graph = Graph::default();
    graph.add(rt, p.data.method, Some(p))?;
    compiler.add_kernel(rt, &graph.bodies)
}

// The method table and the constant, rather than a name or raw address,
// identify a candidate. The VM also checks the actual slot at execution.
// This matters for branches, replacing a virtual receiver and debugger edits.
pub(crate) fn calls(rt: &mut Runtime, p: &Proto<Runtime>) -> lumen_vm::bytecode::jit::llvm::KernelCalls {
    use lumen_vm::bytecode::jit::llvm::KernelCalls;
    let mut calls = KernelCalls::default();
    if rt.debug.attached() || !crate::jit::llvm_application(rt, rt.ts.method(p.data.method).asm)
        || p.max_stack > 256 || !p.data.lookups.is_empty()
    {
        return calls;
    }
    let mut loaded = [None; 256];
    let mut tried = HashMap::new();
    for (pc, i) in p.insns() {
        let reg = i.a();
        match i.op() {
            Some(Op::LoadK) => loaded[reg] = Some(i.du()),
            Some(Op::LoadKX) => loaded[reg] = Some(i.aux as usize),
            Some(Op::Call) if i.b() != 0 && (1..=2).contains(&i.c()) => {
                let Some(k) = loaded[reg].take() else { continue };
                let Some(target) = direct(&p.consts[k]) else { continue };
                let md = rt.ts.method(target);
                let aggregate = |ty: &SigType| match ty {
                    SigType::Type(id) => rt.ts.ty(*id).kind == TypeKind::Struct,
                    SigType::ByRef(_) | SigType::ValueType(_) | SigType::GenericInst { value_type: true, .. } => true,
                    _ => false,
                };
                let sig = md.sig();
                if target == p.data.method || md.impl_flags & 0x40 != 0
                    || !crate::jit::llvm_application(rt, md.asm)
                    || !(sig.params.iter().any(aggregate) || aggregate(&sig.ret)
                        || (sig.has_this && rt.ts.ty(md.owner).kind == TypeKind::Struct))
                    || sig.arg_count() != i.b() - 1
                {
                    continue;
                }
                let graph = tried.entry(target).or_insert_with(|| -> Result<Graph, String> {
                    let mut graph = Graph { hosted: true, ..Graph::default() };
                    graph.add(rt, target, None)?;
                    Ok(graph)
                });
                let attempt = match graph {
                    Ok(graph) => {
                        // SAFETY: the callee is the exact managed method object,
                        // with a closed type layout. The only possible pointer
                        // operands are unboxed numeric values or explicit byrefs.
                        // Their owners remain in the VM until the last read.
                        unsafe { calls.add(rt, p, pc, k, crate::value::T_PTR, &graph.bodies) }
                    }
                    Err(why) => Err(why.clone()),
                };
                if let Err(why) = attempt {
                    if std::env::var_os("LUMEN_LLVM_STATS").is_some() {
                        eprintln!("[llvm] {}@{pc}: using managed dispatch for {} ({why})",
                            p.name, rt.ts.method(target).name);
                    }
                }
            }
            _ => {}
        }
    }
    calls
}

/// Instance storage shared by local records, delegates and sealed
/// interface receivers. Only a proven inert constructor can be elided.
#[cfg(feature = "aot-lowering")]
fn receiver_layout(rt: &mut Runtime, t: TypeId, ctor: MethodId) -> Result<Vec<u32>, String> {
    use crate::translate::record;
    eligible(rt, ctor)?;
    let class = record::class(rt, t, true)
        .ok_or("expected a sealed class with no finalization, initialization or reference fields")?;
    let td = rt.ts.ty(t);
    let mut offsets = vec![];
    for &id in &td.fields {
        let f = rt.ts.field(id);
        if f.is_static() { continue; }
        if f.store != Store::R8 { return Err("only exact double record fields are supported".into()); }
        offsets.push(f.offset);
    }
    offsets.sort_unstable();
    if offsets.windows(2).any(|p| p[1] - p[0] < 8) { return Err("overlapping record fields".into()); }
    if !rt.ts.method(ctor).sig().params.is_empty() {
        return Err("record requires a direct default constructor".into());
    }
    record::constructor(rt, class, ctor).ok_or("constructor contains user code")?;
    Ok(offsets)
}

#[cfg(feature = "aot-lowering")]
fn double_offset(i: &Insn) -> Result<u32, String> {
    let (offset, store, indirect) = crate::objects::field_parts(i.aux);
    if indirect || store != Store::R8 { return Err("unproved record access".into()); }
    // Host class payloads start after the eight-byte object header.
    (offset as u32).checked_sub(8).ok_or_else(|| "invalid field offset".into())
}

/// Supply concrete element and store evidence. A byref in this subset
/// can only originate at LDELEMA on the one locally allocated R8 array.
/// A fresh exact class with no user constructor code can be represented
/// by a sealed shape. Preserve source field identity through the checked
/// layout, never by applying the hosted field offset to a portable object.
#[cfg(feature = "aot-lowering")]
fn record_ops(
    rt: &mut Runtime, p: &Proto<Runtime>,
) -> Result<BTreeMap<usize, lumen_vm::bytecode::jit::llvm::ManagedOp>, String> {
    use lumen_vm::{aot_abi::Shape, bytecode::jit::llvm::ManagedOp as M};

    let mut ops = BTreeMap::new();
    let code: Vec<_> = p.insns().collect();
    let Some(at) = code.iter().position(|(_, i)| i.opcode() == extops::NEWOBJ) else { return Ok(ops) };
    let [(pc, new), (_, copy), (_, target), (call_pc, call), ..] = &code[at..] else {
        return Err("missing object constructor".into());
    };
    if code.iter().any(|(pc, i)| i.target(*pc).is_some_and(|t| *pc <= *call_pc || t <= *call_pc))
        || code[at+1..].iter().any(|(_, i)| i.opcode() == extops::NEWOBJ)
        || copy.op() != Some(Op::Move) || copy.b() != new.a()
        || call.op() != Some(Op::Call) || call.b() != 2 || call.c() != 1
        || target.a() != call.a() || call.a() + 1 != new.a()
    {
        return Err("record needs a single exact instance with a direct default constructor".into());
    }
    let ctor = M::literal(target).and_then(|k| p.consts.get(k)).and_then(direct)
        .ok_or("unresolved record constructor")?;
    #[cfg(feature = "aot-map-lowering")]
    if number_map::lower(rt, p, &code, at, ctor, &mut ops)? { return Ok(ops); }
    #[cfg(feature = "aot-list-lowering")]
    if list::lower(rt, p, &code, at, ctor, &mut ops)? { return Ok(ops); }
    if code.iter().any(|(pc, i)| i.target(*pc).is_some()) {
        return Err("record needs a single exact instance with a direct default constructor".into());
    }
    let offsets = receiver_layout(rt, TypeId(new.aux), ctor)?;
    // Local records cannot escape this entry or see another class layout.
    let shape = Shape::new(1, offsets.len() as u32, 0).ok_or("record exceeds the inline shape")?;
    ops.insert(*pc, M::Record { dst: new.a(), class: None, shape });
    ops.insert(*call_pc, M::Initialized { base: new.a() });
    for (pc, i) in code {
        if matches!(i.opcode(), extops::LDFLD | extops::STFLD) {
            let offset = double_offset(&i)?;
            let field = offsets.binary_search(&offset).map_err(|_| "field outside sealed layout")? as u32;
            ops.insert(pc, if i.opcode() == extops::LDFLD {
                M::GetField { dst: i.a(), base: i.b(), shape, field }
            } else {
                M::SetField { base: i.a(), src: i.b(), shape, field }
            });
        }
    }
    Ok(ops)
}

#[cfg(feature = "aot-lowering")]
fn managed(rt: &mut Runtime, compiler: &mut Compiler, p: &Proto<Runtime>) -> Result<(), String> {
    use crate::types::Prim;
    use lumen_vm::bytecode::jit::llvm::ManagedOp;
    eligible(rt, p.data.method)?;
    #[cfg(feature = "aot-suspension")]
    if compiler.resume_mode().is_some() {
        return task::lower(rt, compiler, p);
    }
    #[cfg(feature = "aot-control")]
    if control::try_lower(rt, compiler, p)? { return Ok(()); }
    let method = rt.ts.method(p.data.method);
    let sig = method.sig();
    if sig.has_this || !matches!(sig.ret, SigType::R8)
        || !p.data.lookups.is_empty() || !p.data.eh.regions.is_empty()
        || rt.ts.ty(method.owner).cctor.is_some()
    {
        return Err("managed exports require a static method without implicit initialization or handlers".into());
    }
    let params = sig.params.iter().map(|t| match t {
        SigType::R8 => Ok(Type::F64),
        SigType::I4 => Ok(Type::I32),
        _ => Err("expected double or int32 managed argument"),
    }).collect::<Result<Vec<_>, _>>()?;
    let double = rt.ts.prim_type(Prim::R8)?;
    let records = record_ops(rt, p)?;
    let text = p.insns().any(|(_, i)| i.opcode() == extops::LDSTR);
    let getter = if text {
        let string = rt.ts.known_type("System.String")?;
        let getter = rt.ts.method_named(string, "get_Length", 0).ok_or("missing System.String.Length")?;
        let md = rt.ts.method(getter);
        md.check_sig()?;
        if md.owner != string || !rt.ts.is_framework(md.asm) || !md.sig().has_this || !md.sig().params.is_empty()
            || !matches!(md.sig().ret, SigType::I4) || md.sig().generic_arity != 0
            || md.sig().vararg || md.sig().unmanaged
        {
            return Err("unproved System.String.Length signature".into());
        }
        // Method definitions and framework MemberRefs use separate
        // caches. Bind the exact callable in either translation path.
        let method = rt.cached_method(getter).map(Value::identity);
        let icall = rt.icall_value("System.String::get_Length()").as_ref().map(Value::identity);
        [method, icall]
    } else { [None, None] };
    compiler.add_managed(rt, p, 0..params.len(), Some(&params), |pc, i| {
        if let Some(op) = records.get(&pc) { return Ok(Some(op.clone())); }
        let (a, b, c) = (i.a(), i.b(), i.c());
        if text {
            // Use the metadata literal itself. Going through the hosted
            // object cache would keep a target-dependent pointer alive.
            if i.opcode() == extops::LDSTR {
                let key = rt.literal_key(i.aux).ok_or("unknown IL string literal")?;
                let entry = rt.ts.universe.get(key.asm).user_string_entry(key.token)
                    .ok_or("invalid IL string token")?;
                let text = String::from_utf16(&entry.code_units().collect::<Vec<_>>())
                    .map_err(|_| "unpaired surrogate needs raw UTF-16 storage")?;
                return Ok(Some(ManagedOp::Text {
                    dst: a, mode: lumen_vm::aot_abi::UTF16, bytes: text.into_bytes(),
                }));
            }
            if let Some(v @ Value::Func(_)) = ManagedOp::literal(i).and_then(|k| p.consts.get(k)) {
                if !getter.contains(&Some(v.identity())) { return Err("unproved call on a managed string".into()); }
                return Ok(Some(ManagedOp::LengthFunction { dst: a }));
            }
            if i.opcode() == extops::NULLCHK { return Ok(Some(ManagedOp::NonNullText { base: a })); }
            if let Some(call) = ManagedOp::length_call(i, true) { return Ok(Some(call)); }
        }
        let r8 = i.aux == Store::R8 as u32;
        use extops::*;
        Ok(Some(match i.opcode() {
            NEWARR => {
                let t = rt.ts.ty(TypeId(i.aux));
                if t.kind != TypeKind::SzArray || t.element != Some(double) {
                    return Err("expected a single-dimensional System.Double[]".into());
                }
                ManagedOp::New { dst: a, length: b }
            }
            STELEM if r8 => ManagedOp::Write { array: a, index: b, src: c },
            LDELEM if r8 => ManagedOp::Read { dst: a, array: b, index: c },
            LDELEMA if i.aux == 0 => ManagedOp::Element { dst: a, array: b, index: c },
            LDIND if r8 && c == 0 => ManagedOp::Load { dst: a, byref: b },
            STIND if r8 && c == 0 => ManagedOp::Store { byref: a, src: b },
            LDELEM | STELEM | LDELEMA | LDIND | STIND => return Err("unsupported managed element representation".into()),
            _ => return Ok(None),
        }))
    })
}

/// The status ABI makes a failed type initialization visible to the caller.
/// Only static, non-generic doubles owned by this exact type are eligible.
/// A different owner would require a distinct trigger at the access site.
#[cfg(feature = "aot-lowering")]
fn guarded(rt: &mut Runtime, compiler: &mut Compiler, p: &Proto<Runtime>) -> Result<(), String> {
    use crate::types::FieldId;
    use lumen_vm::bytecode::jit::llvm::{NumericBody, NumericOp};

    let m = rt.ts.method(p.data.method);
    let owner = m.owner;
    let sig = m.sig();
    if !m.is_static() || sig.has_this || !matches!(sig.ret, SigType::R8)
        || !sig.params.iter().all(|ty| matches!(ty, SigType::R8))
    {
        return Err("guarded CIL exports require an exact static double signature".into());
    }
    let ctor = rt.ts.ty(owner).cctor.ok_or("selected type has no initializer")?;
    eligible_body(rt, ctor, true)?;
    let identity = rt.ts.method(ctor).rid;
    let init = crate::translate::translate(rt, ctor)?;
    let mut entry = NumericBody::new(p, 0..usize::from(p.nparams));
    let mut body = NumericBody::new(&init, 0..0);
    let mut fields = HashSet::new();
    let mut failure = None;
    let mut triggers = !rt.ts.initialises_lazily(owner);
    for (numeric, initializing) in [(&mut entry, false), (&mut body, true)] {
        let proto = numeric.proto;
        if !proto.data.lookups.is_empty() || !proto.data.eh.regions.is_empty() {
            return Err("type initialization with handlers or generic lookups requires managed calls".into());
        }
        let mut null = None;
        for (pc, i) in proto.insns() {
            if i.target(pc).is_some() || matches!(i.op(), Some(Op::Call | Op::TailCall)) {
                return Err(format!("guarded CIL control flow is not closed at pc {pc}"));
            }
            match i.opcode() {
                extops::LDSFLD | extops::STSFLD => {
                    let id = FieldId(i.aux);
                    let f = rt.ts.field(id);
                    let write = i.opcode() == extops::STSFLD;
                    if f.owner != owner || !matches!(f.ty, SigType::R8) || !f.is_static()
                        || f.is_literal() || (f.is_init_only() && write && !initializing)
                        || f.flags & 0x0100 != 0 // HasFieldRVA
                        || rt.ts.field_has_attribute(id, "System.ThreadStaticAttribute")
                    {
                        return Err(format!("unsupported static field {} at pc {pc}", f.name));
                    }
                    if !initializing { triggers = true; }
                    let slot = f.rid; // Stable metadata row, independent of resolution order.
                    if fields.insert(slot) { compiler.numeric_slot(slot, 0.0)?; }
                    numeric.ops.insert(pc, if write { NumericOp::Write { slot } } else { NumericOp::Read { slot } });
                }
                extops::THROW if initializing && null == Some(i.a()) => {
                    // A proven throw null has a fixed failure outcome. The
                    // outer exception is cached by the shared type guard.
                    let code = crate::exceptions::hresult("System.TypeInitializationException");
                    failure = Some((pc, code as u32));
                    break;
                }
                _ if i.is_ext() => return Err(format!("unsupported guarded CIL instruction at pc {pc}")),
                _ => {}
            }
            null = (i.op() == Some(Op::LoadNil)).then_some(i.a());
        }
    }
    if !triggers {
        return Err("beforefieldinit type has no triggering field access in this method".into());
    }
    compiler.add_numeric(rt, &[entry])?;
    compiler.guard_numeric(&body, identity, failure, false)
}
