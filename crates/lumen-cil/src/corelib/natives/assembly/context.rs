//! CoreLib owns the AssemblyLoadContext objects, locks, events and unloading
//! state. The native binder maps a per-runtime scope to the managed GCHandle.
//! Unload prevents further binds and transfers the strong handle. Existing
//! type and method descriptors can still be in use, so scopes and metadata
//! stay valid through Runtime destruction. A private image keeps its context
//! alive just as its managed Assembly object does.

use super::*;
use super::super::reflection::exception;
use super::super::threading::gc_handle_make_weak;
use super::super::win::wide_string;
use crate::metadata::resolve::ImageLoadError;
use std::path::PathBuf;

const ALC: &str = "System.Runtime.Loader.AssemblyLoadContext";

struct Context {
    handle: isize,
    collectible: bool,
    unloading: bool,
    image_root: Option<Value>,
}

#[derive(Default)]
pub(super) struct Contexts {
    default: Option<Context>,
    custom: Vec<Context>,
}

impl Contexts {
    pub(super) fn active(&self) -> bool {
        self.default.is_some() || !self.custom.is_empty()
    }

    fn get(&self, scope: usize) -> Option<&Context> {
        if scope == 0 { self.default.as_ref() } else { self.custom.get(scope - 1) }
    }

    pub(super) fn collectible(&self, scope: usize) -> bool {
        self.get(scope).is_some_and(|c| c.collectible)
    }

    fn identify(&self, rt: &CilCtx, obj: &Value) -> Option<usize> {
        let matches = |c: &Context| rt.finalizers.handles.target(c.handle).identity() == obj.identity();
        if self.default.as_ref().is_some_and(matches) {
            return Some(0);
        }
        self.custom.iter().position(matches).map(|i| i + 1)
    }
}

fn live(rt: &mut CilCtx, scope: usize) -> R<usize> {
    match rt.assemblies.contexts.get(scope) {
        Some(c) if c.unloading => Err(exception(rt, "System.InvalidOperationException", "The assembly load context is unloading.")),
        None if scope == 0 => Ok(scope),
        Some(_) => Ok(scope),
        None => rt.bad_program("unknown assembly load context"),
    }
}

pub(super) fn load_scope(rt: &mut CilCtx, context: &Value, requester: &Value) -> R<usize> {
    if !context.is_null() {
        let Some(scope) = rt.assemblies.contexts.identify(rt, context) else { return rt.bad_program("unknown load context") };
        return live(rt, scope);
    }
    if !requester.is_null() {
        let id = object_assembly(rt, requester)?;
        let scope = rt.ts.universe.scope_of(id);
        return live(rt, scope);
    }
    if rt.assemblies.contexts.custom.is_empty() {
        return Ok(0);
    }
    // Assembly.Load from managed code inherits the requesting assembly's
    // context unless a contextual reflection scope was supplied.
    let core = rt.ts.corelib_asm();
    let core = rt.lift(core)?;
    let owner = managed_frames(rt).into_iter().map(|(m, _)| rt.ts.method(m).asm).find(|&a| a != core);
    let scope = owner.map_or(0, |id| rt.ts.universe.scope_of(id));
    live(rt, scope)
}

/// CoreLib validates the returned assembly and the requested simple name.
pub(super) fn resolve(rt: &mut CilCtx, scope: usize, method: &str, requested: &Value) -> R<Value> {
    let Some(c) = rt.assemblies.contexts.get(scope) else { return Ok(Value::Null) };
    let ctx = rt.finalizers.handles.target(c.handle);
    if ctx.is_null() {
        return Ok(Value::Null);
    }
    let m = rt.corelib_method(ALC, method, 1)?;
    let f = rt.method_value(m);
    rt.call_func(f, &[ctx, requested.clone()])
}

fn bind(rt: &mut CilCtx, native: isize, bytes: Vec<u8>, path: Option<PathBuf>, out: Addr) -> R<()> {
    let Some(scope) = usize::try_from(native).ok().and_then(|n| n.checked_sub(1)) else {
        return rt.bad_program("invalid assembly binder");
    };
    live(rt, scope)?;
    let before = rt.ts.universe.assemblies().len();
    let id = match rt.ts.universe.load_in_context(scope, bytes, path) {
        Ok(id) => id,
        Err(ImageLoadError::Invalid) => return Err(exception(rt, "System.BadImageFormatException", "Not a managed assembly.")),
        Err(ImageLoadError::Conflict(name)) => return Err(exception(rt, "System.IO.FileLoadException", format!("Another image named '{name}' is already bound."))),
    };
    if scope != 0 {
        let context = &mut rt.assemblies.contexts.custom[scope - 1];
        if context.collectible && context.image_root.is_none() {
            context.image_root = Some(rt.finalizers.handles.target(context.handle));
        }
    }
    let assembly = assembly_for(rt, id)?;
    if id.0 as usize == before {
        let m = rt.corelib_method(ALC, "OnAssemblyLoad", 1)?;
        let f = rt.method_value(m);
        rt.call_func(f, std::slice::from_ref(&assembly))?;
    }
    set_out(out, &assembly);
    Ok(())
}

impl crate::runtime::Runtime {
    pub(crate) fn collectible_assembly(&self, id: AsmId) -> bool {
        self.assemblies.contexts.collectible(self.ts.universe.scope_of(id))
    }
}

pub(in crate::corelib::natives) fn collectible_type(rt: &CilCtx, t: TypeId) -> bool {
    let d = rt.ts.ty(t);
    if let Some(def) = d.def {
        if rt.collectible_assembly(def.asm) {
            return true;
        }
    }
    generic::declaring_type(rt, t).is_some_and(|owner| collectible_type(rt, owner))
        || rt.ts.type_components(t).any(|a| collectible_type(rt, a))
}

#[lumen_bind::module(name = "assembly_contexts")]
pub mod contexts {
    use super::*;

    #[op(rename(cil = "QCall!AssemblyNative_InitializeAssemblyLoadContext"))]
    pub fn initialize(rt: &mut CilCtx, handle: isize, is_default: i32, collectible: i32) -> Result<isize, Value> {
        if handle == 0 {
            return Err(rt.exc(RtExc::OutOfMemory));
        }
        let context = Context { handle, collectible: collectible != 0, unloading: false, image_root: None };
        if is_default != 0 {
            if context.collectible || rt.assemblies.contexts.default.is_some() {
                return rt.bad_program("invalid default assembly load context");
            }
            rt.assemblies.contexts.default = Some(context);
            return Ok(1);
        }
        rt.assemblies.contexts.custom.push(context);
        Ok(1 + rt.assemblies.contexts.custom.len() as isize)
    }

    #[op(rename(cil = "QCall!AssemblyNative_PrepareForAssemblyLoadContextRelease"))]
    pub fn release(rt: &mut CilCtx, native: isize, strong: isize) -> Result<(), Value> {
        if strong == 0 {
            return Err(rt.exc(RtExc::OutOfMemory));
        }
        let index = usize::try_from(native).ok().and_then(|n| n.checked_sub(2));
        let ctx = index.and_then(|i| rt.assemblies.contexts.custom.get_mut(i));
        let Some(ctx) = ctx.filter(|c| c.collectible && !c.unloading) else {
            gc_handle_free(rt, strong);
            return rt.bad_program("invalid collectible context release");
        };
        // InitiateUnload raised the managed event before reaching this point.
        // Publish the strong root before dropping the original handle.
        let empty = ctx.image_root.is_none();
        let old = std::mem::replace(&mut ctx.handle, strong);
        ctx.unloading = true;
        ctx.image_root = None;
        gc_handle_free(rt, old);
        if empty {
            // No private image can ask for this context again. The event
            // and its callbacks have returned, so the binder needs no root.
            gc_handle_make_weak(rt, strong);
        }
        Ok(())
    }

    #[op(rename(cil = "QCall!AssemblyNative_GetLoadContextForAssembly"))]
    pub fn get_context(rt: &mut CilCtx, handle: Addr) -> Result<isize, Value> {
        let id = qcall_id(rt, handle)?;
        let scope = rt.ts.universe.scope_of(id);
        if scope == 0 {
            // CoreLib uses zero to select the managed Default singleton.
            return Ok(0);
        }
        match rt.assemblies.contexts.get(scope) {
            Some(c) => Ok(c.handle),
            None => rt.bad_program("assembly has no load context"),
        }
    }

    #[op(rename(cil = "QCall!AssemblyNative_LoadFromPath"))]
    pub fn load_path(rt: &mut CilCtx, native: isize, il: Addr, image_or_out: Addr, result: Option<Addr>) -> Result<(), Value> {
        // CoreLib 11 removed the optional native-image path. In older CoreLibs
        // it precedes the ObjectHandleOnStack result, even for an IL-only load.
        let out = result.unwrap_or(image_or_out);
        if result.is_some() && image_or_out.0 != 0 {
            return Err(exception(rt, "System.PlatformNotSupportedException", "Native assembly images are not supported."));
        }
        if il.0 == 0 {
            return Err(exception(rt, "System.ArgumentNullException", "An assembly path is required."));
        }
        // SAFETY: the managed interop stub supplies a NUL-terminated UTF-16 path.
        let path = PathBuf::from(unsafe { wide_string(il.0) });
        if !path.is_absolute() {
            return Err(exception(rt, "System.ArgumentException", "An absolute assembly path is required."));
        }
        let bytes = std::fs::read(&path).map_err(|e| {
            let ty = match e.kind() {
                std::io::ErrorKind::NotFound => "System.IO.FileNotFoundException",
                std::io::ErrorKind::PermissionDenied => "System.UnauthorizedAccessException",
                _ => "System.IO.FileLoadException",
            };
            exception(rt, ty, format!("{}: {e}", path.display()))
        })?;
        bind(rt, native, bytes, Some(path), out)
    }

    #[op(rename(cil = "QCall!AssemblyNative_LoadFromStream"))]
    pub fn load_stream(rt: &mut CilCtx, native: isize, data: Addr, length: i32, _symbols: Addr, _symbol_len: i32, out: Addr) -> Result<(), Value> {
        if length <= 0 || data.0 == 0 {
            return Err(exception(rt, "System.BadImageFormatException", "Empty assembly image."));
        }
        // SAFETY: the managed span is pinned for the duration of this call.
        let bytes = unsafe { mem::bytes(data.0, length as usize) }.to_vec();
        bind(rt, native, bytes, None, out)
    }

    #[op(rename(cil = "override System.RuntimeType::get_IsCollectible()"))]
    pub fn type_collectible(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        let t = receiver(rt, &this)?;
        Ok(collectible_type(rt, t))
    }

    #[op(rename(cil = "System.Runtime.Loader.AssemblyLoadContext::IsTracingEnabled"))]
    pub fn tracing() -> bool {
        // No EventPipe assembly loader provider is registered by this host.
        false
    }
}

pub(super) fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<contexts::Module>(table);
}
