//! Reflection objects for the assemblies in this runtime's metadata universe.
//! Each loaded PE has one manifest module. Opaque native handles are 1-based
//! indices into that universe, never pointers into metadata or managed objects.
//! AssemblyLoadContext.Default and its events are CoreLib's managed objects.

mod context;
mod info;
mod lookup;

pub(super) use context::collectible_type;

use std::collections::HashMap;

use super::methodinfo::{generic, invoke, method_info, set_named};
use super::reflection::{qcall_type, receiver, run_class_init, set_out};
use super::threading::threading::gc_handle_free;
use crate::bind::{Addr, CilCtx};
use crate::corelib::mem;
use crate::metadata::{AsmId, Assembly, DefRef};
use crate::runtime::RtExc;
use crate::types::{MethodId, TypeId};
use crate::value::Value;
#[cfg(feature = "jit")]
use lumen_vm::bytecode::{Callee, Lang};

type R<T> = Result<T, Value>;

#[derive(Default)]
pub(crate) struct Assemblies {
    pub(crate) entry: Option<AsmId>,
    pub(super) reflection_fields: HashMap<TypeId, HashMap<String, u32>>,
    pub(super) inherited_methods: HashMap<(MethodId, TypeId), Value>,
    pub(super) reflected_types: HashMap<usize, TypeId>,
    pub(super) invocation_plans: HashMap<MethodId, std::rc::Rc<invoke::Plan>>,
    objects: HashMap<AsmId, Value>,
    modules: HashMap<AsmId, Value>,
    contexts: context::Contexts,
}

/// Run CoreLib's own event dispatch on a normal exit. In particular we don't
/// activate an otherwise unused load context merely to raise this event.
pub(crate) fn on_process_exit(rt: &mut CilCtx) -> R<()> {
    if rt.assemblies.contexts.active() {
        let m = rt.corelib_method("System.Runtime.Loader.AssemblyLoadContext", "OnProcessExit", 0)?;
        let f = rt.method_value(m);
        rt.call_func(f, &[])?;
    }
    Ok(())
}

fn assembly_for(rt: &mut CilCtx, id: AsmId) -> R<Value> {
    if let Some(v) = rt.assemblies.objects.get(&id) {
        return Ok(v.clone());
    }
    let ty = rt.ts.known_type("System.Reflection.RuntimeAssembly");
    let ty = rt.lift(ty)?;
    let v = rt.new_object(ty)?;
    set_named(rt, &v, ty, "m_assembly", Value::NInt(i64::from(id.0) + 1))?;
    rt.assemblies.objects.insert(id, v.clone());
    Ok(v)
}

pub(super) fn module_for(rt: &mut CilCtx, id: AsmId) -> R<Value> {
    if let Some(v) = rt.assemblies.modules.get(&id) {
        return Ok(v.clone());
    }
    let assembly = assembly_for(rt, id)?;
    let ty = rt.ts.known_type("System.Reflection.RuntimeModule");
    let ty = rt.lift(ty)?;
    let v = rt.new_object(ty)?;
    set_named(rt, &v, ty, "m_runtimeAssembly", assembly)?;
    set_named(rt, &v, ty, "m_pData", Value::NInt(i64::from(id.0) + 1))?;
    rt.assemblies.modules.insert(id, v.clone());
    Ok(v)
}

fn type_assembly(rt: &mut CilCtx, ty: &Value) -> R<AsmId> {
    let mut t = receiver(rt, ty)?;
    loop {
        let d = rt.ts.ty(t);
        if let Some(def) = d.def {
            return Ok(def.asm);
        }
        if rt.ts.function_signature(t).is_some() {
            let core = rt.ts.corelib_asm();
            return rt.lift(core);
        }
        let Some(next) = d.element.or(d.generic_def).or_else(|| generic::declaring_type(rt, t)) else {
            return rt.bad_program("type has no defining assembly");
        };
        t = next;
    }
}

pub(super) fn object_assembly(rt: &mut CilCtx, assembly: &Value) -> R<AsmId> {
    for (&id, obj) in &rt.assemblies.objects {
        if assembly.identity() == obj.identity() {
            return Ok(id);
        }
    }
    rt.bad_program("unrecognized runtime assembly")
}

pub(super) fn module_assembly(rt: &mut CilCtx, module: &Value) -> R<AsmId> {
    for (&id, obj) in &rt.assemblies.modules {
        if module.identity() == obj.identity() {
            return Ok(id);
        }
    }
    rt.bad_program("unrecognized runtime module")
}

fn native_id(rt: &mut CilCtx, token: usize) -> R<AsmId> {
    if let Some(index) = token.checked_sub(1).filter(|&i| i < rt.ts.universe.assemblies().len()) {
        Ok(AsmId(index as u32))
    } else {
        rt.bad_program("invalid manifest module or assembly handle")
    }
}

/// QCallAssembly and QCallModule both store the slot address then the handle.
pub(super) fn qcall_id(rt: &mut CilCtx, handle: Addr) -> R<AsmId> {
    if handle.0 == 0 {
        return rt.null_ref();
    }
    // SAFETY: the incoming QCall struct contains two native words.
    let token = unsafe { mem::read::<usize>(handle.0 + 8) };
    native_id(rt, token)
}

/// Walk both physical frames and the managed methods spliced into them.
/// Stack crawls and diagnostics must agree about the innermost caller.
pub(super) fn managed_frames(rt: &mut CilCtx) -> Vec<(MethodId, u32)> {
    let mut frames = Vec::new();
    for frame in rt.thread().frames() {
        let p = frame.proto;
        if p.data.eh.transparent_adapter { continue; }
        #[cfg(feature = "jit")]
        if let Some(inlined) = &p.inlined {
            for (constant, pc) in inlined.at(frame.pc) {
                if let Some(v) = constant.and_then(|k| p.consts.get(k)) {
                    if let Callee::Closure(c) = CilCtx::callee(v) {
                        frames.push((c.proto.data.method, c.proto.line_at(pc)));
                    }
                }
            }
        }
        frames.push((p.data.method, p.line_at(frame.pc)));
    }
    frames
}

/// The stack crawl mark belongs to the method calling the shared
/// GetExecutingAssembly(ref StackCrawlMark) bridge. Include any methods that
/// were spliced into their callers, in the same order as real frames.
fn requesting_assembly(rt: &mut CilCtx, mark: Addr) -> R<AsmId> {
    if mark.0 == 0 {
        return rt.null_ref();
    }
    // SAFETY: StackCrawlMarkHandle wraps a pointer to a managed i32 local.
    let slot = unsafe { mem::read::<usize>(mark.0) };
    if slot == 0 {
        return rt.null_ref();
    }
    let skip = unsafe { mem::read::<i32>(slot) };
    if !(0..=2).contains(&skip) {
        return rt.bad_program("invalid assembly stack crawl mark");
    }
    let frames = managed_frames(rt);
    let core = rt.ts.corelib_asm();
    let core = rt.lift(core)?;
    let bridge = frames.iter().position(|&(m, _)| {
        let md = rt.ts.method(m);
        md.asm == core && md.name == "GetExecutingAssembly" && md.sig().params.len() == 1
            && rt.ts.ty(md.owner).name.as_ref() == "System.Reflection.Assembly"
    });
    let owner = bridge.map_or(0, |i| i + 1);
    // CallingAssembly at the root of the managed stack returns the outermost
    // assembly. It may differ from the executable's entry assembly.
    match frames.get(owner + skip as usize).or_else(|| frames.last()) {
        Some(&(m, _)) => Ok(rt.ts.method(m).asm),
        None => rt.bad_program("no managed caller for executing assembly"),
    }
}

fn module_type(rt: &mut CilCtx, id: AsmId) -> R<Option<TypeId>> {
    let Some(rid) = rt.ts.universe.get(id).find_type("", "<Module>") else { return Ok(None) };
    let t = rt.ts.type_from_def(DefRef { asm: id, rid });
    rt.lift(t).map(Some)
}

/// Exported nested types require public accessibility at every level.
fn visible(asm: &Assembly, mut rid: u32) -> bool {
    for _ in 0..asm.type_def_count() {
        let visibility = asm.type_flags(rid) & 7;
        match asm.enclosing(rid) {
            None => return visibility == 1,
            Some(parent) if visibility == 2 => rid = parent,
            Some(_) => return false,
        }
    }
    false
}

/// Visibility applies to the enclosing declarations and to each type
/// exposed by a constructed, derived or function-pointer signature.
fn visible_type(rt: &CilCtx, t: TypeId) -> bool {
    let descriptor = rt.ts.ty(t);
    if let Some(def) = descriptor.def {
        if !visible(rt.ts.universe.get(def.asm), def.rid) {
            return false;
        }
    }
    rt.ts.type_components(t).all(|part| visible_type(rt, part))
}

fn defined_types(rt: &mut CilCtx, id: AsmId, exported: bool, out: Addr, errors: Option<Addr>) -> R<()> {
    let asm = rt.ts.universe.get(id).clone();
    let mut types = Vec::new();
    let mut exceptions = Vec::new();
    for rid in 1..=asm.type_def_count() {
        if (rid == 1 && asm.type_name(rid).ok() == Some(("", "<Module>"))) || (exported && !visible(&asm, rid)) {
            continue;
        }
        let desc = rt.ts.type_from_def(DefRef { asm: id, rid });
        match rt.lift(desc).and_then(|t| rt.type_object(t)) {
            Ok(v) => types.push(v),
            Err(e) if errors.is_some() && crate::exceptions::catchable(&e) => {
                // CoreLib creates ReflectionTypeLoadException with a null
                // element for each missing type and separate load failures.
                types.push(Value::Null);
                exceptions.push(e);
            }
            Err(e) => return Err(e),
        }
    }
    let result = rt.new_ref_array("System.RuntimeType", &types)?;
    if let Some(slot) = errors {
        let value = if exceptions.is_empty() { Value::Null } else { rt.new_ref_array("System.Exception", &exceptions)? };
        set_out(slot, &value);
    }
    set_out(out, &result);
    Ok(())
}

#[lumen_bind::module(name = "assemblies")]
pub mod loader {
    use super::*;

    // Lumen can swap callable implementations, but does not apply the
    // ECMA metadata/IL/PDB deltas accepted by CLR edit-and-continue.
    #[op(rename(cil = "QCall!AssemblyNative_IsApplyUpdateSupported"))]
    pub fn metadata_updates_supported() -> bool {
        false
    }

    #[op(rename(cil = "QCall!AssemblyNative_ApplyUpdate"))]
    pub fn apply_update(
        rt: &mut CilCtx, _assembly: Addr, _metadata: Addr, _meta_len: i32,
        _il: Addr, _il_len: i32, _pdb: Addr, _pdb_len: i32,
    ) -> Result<(), Value> {
        Err(super::super::reflection::exception(rt, "System.NotImplementedException", "Metadata deltas are not supported."))
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetExecutingAssembly"))]
    pub fn executing(rt: &mut CilCtx, mark: Addr, out: Addr) -> Result<(), Value> {
        let id = requesting_assembly(rt, mark)?;
        let a = assembly_for(rt, id)?;
        set_out(out, &a);
        Ok(())
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetEntryAssembly"))]
    pub fn entry(rt: &mut CilCtx, out: Addr) -> Result<(), Value> {
        let a = match rt.assemblies.entry {
            Some(id) => assembly_for(rt, id)?,
            None => Value::Null,
        };
        set_out(out, &a);
        Ok(())
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_IsVisible"))]
    pub fn is_visible(rt: &mut CilCtx, ty: Addr) -> Result<bool, Value> {
        let t = qcall_type(rt, ty)?;
        Ok(visible_type(rt, t))
    }

    #[op(rename(cil = "System.RuntimeTypeHandle::GetAssemblyIfExists"))]
    pub fn type_owner(rt: &mut CilCtx, ty: Value) -> Result<Value, Value> {
        let id = type_assembly(rt, &ty)?;
        assembly_for(rt, id)
    }

    #[op(rename(cil = "System.RuntimeTypeHandle::GetModuleIfExists"))]
    pub fn type_module(rt: &mut CilCtx, ty: Value) -> Result<Value, Value> {
        let id = type_assembly(rt, &ty)?;
        module_for(rt, id)
    }

    #[op(rename(cil = "System.Reflection.RuntimeAssembly::GetManifestModule"))]
    pub fn manifest(rt: &mut CilCtx, assembly: Value) -> Result<Value, Value> {
        let id = object_assembly(rt, &assembly)?;
        module_for(rt, id)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeAssembly::get_EntryPoint()"))]
    pub fn entry_point(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let id = object_assembly(rt, &this)?;
        let Some(token) = rt.ts.universe.get(id).entry_point() else { return Ok(Value::Null) };
        if token.table() != Some(cildec::TableId::MethodDef) {
            return rt.bad_program("expected a managed entry point");
        }
        let method = rt.ts.method_from_def(id, token.rid());
        let method = rt.lift(method)?;
        method_info(rt, method)
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetAssemblyCount"))]
    pub fn assembly_count(rt: &mut CilCtx) -> u32 {
        rt.ts.universe.assemblies().len() as u32
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetLoadedAssemblies"))]
    pub fn loaded(rt: &mut CilCtx, out: Addr) -> Result<(), Value> {
        let count = assembly_count(rt);
        let all: Vec<_> = (0..count).map(|id| assembly_for(rt, AsmId(id))).collect::<R<_>>()?;
        let arr = rt.new_ref_array("System.Reflection.Assembly", &all)?;
        set_out(out, &arr);
        Ok(())
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetModules"))]
    pub fn modules(rt: &mut CilCtx, handle: Addr, _load: i32, _resources: i32, out: Addr) -> Result<(), Value> {
        let id = qcall_id(rt, handle)?;
        let module = module_for(rt, id)?;
        let arr = rt.new_ref_array("System.Reflection.RuntimeModule", &[module])?;
        set_out(out, &arr);
        Ok(())
    }

    #[op(rename(cil = "QCall!RuntimeModule_GetTypes"))]
    pub fn module_types(rt: &mut CilCtx, handle: Addr, out: Addr, errors: Addr) -> Result<(), Value> {
        let id = qcall_id(rt, handle)?;
        defined_types(rt, id, false, out, Some(errors))
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetExportedTypes"))]
    pub fn exported_types(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        let id = qcall_id(rt, handle)?;
        defined_types(rt, id, true, out, None)
    }

    #[op(rename(cil = "QCall!ModuleHandle_GetModuleType"))]
    pub fn global_type(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        let id = qcall_id(rt, handle)?;
        let ty = match module_type(rt, id)? {
            Some(t) => rt.type_object(t)?,
            None => Value::Null,
        };
        set_out(out, &ty);
        Ok(())
    }

    #[op(rename(cil = "QCall!ReflectionInvocation_RunModuleConstructor"))]
    pub fn run_module_constructor(rt: &mut CilCtx, handle: Addr) -> Result<(), Value> {
        let id = qcall_id(rt, handle)?;
        if let Some(t) = module_type(rt, id)? {
            run_class_init(rt, t)?;
        }
        Ok(())
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<loader::Module>(table);
    context::install(table);
    info::install(table);
    lookup::install(table);
}
