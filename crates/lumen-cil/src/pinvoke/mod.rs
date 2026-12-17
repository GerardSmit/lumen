//! P/Invoke into real native libraries: the `[DllImport]` methods of application assemblies
//! (and the ones `[LibraryImport]` generates), unmanaged `calli`, delegates passed to native code
//! and `[UnmanagedCallersOnly]` entry points, on Windows and every Unix (Linux, Android, macOS,
//! iOS) on x86-64 and AArch64; on iOS the thunks are `lumen_codegen::ffi`'s precompiled ones.
//! With the optional native bridge enabled on an unsupported platform, imports throw
//! `DllNotFoundException`. Without the bridge, callers get `PlatformNotSupportedException`
//! upon attempting native calls. Managed function pointers and data marshalling still work.
//!
//! CoreLib's own imports (`QCall`, `libSystem.Native`, the framework's `kernel32` calls) stay on
//! Lumen's natives (`corelib::natives`); this module only binds imports of non-framework
//! assemblies. Library loading is `lumen_os::dynlib`, the call and callback thunks are
//! `lumen_codegen::ffi`; what is CLR-specific lives here: library probing as .NET does it, entry
//! point names, the marshalling plans (`plan`), struct layouts ([`layout`]), last-error
//! semantics and callbacks (`callback`).
//!
//! Probing for `[DllImport("name")]`: the directory of the importing assembly, then the system
//! search path, trying (when `name` has no suffix) `name.dll` and `name` on Windows,
//! `libname.so`, `name.so`, `libname`, `name` on Linux and Android, and `libname.dylib`,
//! `name.dylib`, `libname`, `name` on Apple targets (`libc` is the C library itself, as in CoreCLR). On Windows an
//! entry point that is not `ExactSpelling` is also looked up with the `A`/`W` suffix of its
//! `CharSet`.

#[cfg(feature = "interop")]
mod call;
#[cfg(feature = "interop")]
pub(crate) mod callback;
pub(crate) mod layout;
mod marshal_as;
#[cfg(feature = "interop")]
pub(crate) mod plan;
mod strings;

#[cfg(feature = "interop")]
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
#[cfg(feature = "interop")]
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[cfg(feature = "interop")]
use lumen_codegen::ffi::Thunk;
#[cfg(feature = "interop")]
use lumen_codegen::Signature;

#[cfg(feature = "interop")]
use self::call::Stub;
#[cfg(feature = "interop")]
use self::layout::CharSet;
use self::layout::NativeLayout;
#[cfg(feature = "interop")]
use self::plan::Mode;
#[cfg(feature = "interop")]
use crate::generics::GenericArgs;
use crate::heap::{alloc, ObjData, NO_TYPE};
use crate::metadata::{AsmId, MethodSignature};
use crate::runtime::Runtime;
use crate::types::{MethodId, TypeId};
use crate::value::Value;

#[cfg(feature = "interop")]
pub(crate) use self::callback::{delegate_for_pointer, delegate_pointer, unmanaged_entry};

type R<T> = Result<T, Value>;

#[cfg(feature = "interop")]
thread_local! {
    /// The runtime of the P/Invoke call in progress on this thread (callbacks run on it).
    static CURRENT: Cell<*mut Runtime> = const { Cell::new(std::ptr::null_mut()) };
}

#[cfg(feature = "interop")]
const IMPORT_EXACT_SPELLING: u16 = 0x1;
#[cfg(feature = "interop")]
const IMPORT_SET_LAST_ERROR: u16 = 0x40;
#[cfg(feature = "interop")]
const METHOD_PRESERVE_SIG: u16 = 0x80;

#[cfg(feature = "interop")]
/// An unmanaged `calli` site: its signature and the plan built on first use.
struct CalliSite {
    asm: AsmId,
    sig: MethodSignature,
    plan: Option<Rc<plan::Plan>>,
}

/// P/Invoke state of a runtime.
#[derive(Default)]
pub struct State {
    #[cfg(feature = "interop")]
    libraries: HashMap<String, &'static lumen_os::dynlib::DynLib>,
    #[cfg(feature = "interop")]
    /// NativeLibrary.Load owns one loader reference per successful request.
    /// It must never release the independently cached DllImport reference.
    explicit: HashMap<usize, Vec<lumen_os::dynlib::DynLib>>,
    #[cfg(feature = "interop")]
    thunks: HashMap<Signature, Rc<Thunk>>,
    pub(crate) layouts: HashMap<TypeId, Rc<NativeLayout>>,
    pub(crate) laying_out: Vec<TypeId>,
    #[cfg(feature = "interop")]
    callis: Vec<CalliSite>,
    #[cfg(feature = "interop")]
    calli_values: HashMap<(u32, u64), Value>,
    #[cfg(feature = "interop")]
    pub(crate) callbacks: Vec<callback::Callback>,
    #[cfg(feature = "interop")]
    /// Callback index by delegate identity, by `[UnmanagedCallersOnly]` method, by thunk address.
    pub(crate) delegate_callbacks: HashMap<usize, usize>,
    #[cfg(feature = "interop")]
    pub(crate) method_callbacks: HashMap<MethodId, usize>,
    #[cfg(feature = "interop")]
    pub(crate) thunk_owner: HashMap<u64, usize>,
    #[cfg(feature = "interop")]
    /// Delegates over native function pointers (`GetDelegateForFunctionPointer`): identity to
    /// pointer, and the delegates themselves so identities stay unique.
    pub(crate) native_delegates: HashMap<usize, u64>,
    #[cfg(feature = "interop")]
    pub(crate) native_delegate_values: Vec<Value>,
    #[cfg(feature = "interop")]
    /// An exception a callback threw, rethrown when the native call returns.
    pub(crate) pending: Option<Value>,
    #[cfg(feature = "interop")]
    safe_handle_aux: Option<u32>,
}

/// Whether this build can call native libraries.
pub fn supported() -> bool {
    #[cfg(feature = "interop")]
    {
        lumen_codegen::ffi::supported() && cfg!(any(windows, unix))
    }
    #[cfg(not(feature = "interop"))]
    {
        false
    }
}

/// Zero identifies a managed FNPTR. No site table or native pointers are
/// needed when all other FNPTRs raise an exception at the call site.
#[cfg(not(feature = "interop"))]
pub(crate) const DISABLED_SITE: u32 = 1;

/// Keep the same registration API for callers constructing bytecode directly.
/// A disabled site never owns native state, so it need not retain the signature.
#[cfg(not(feature = "interop"))]
pub fn register_calli(_rt: &mut Runtime, _asm: AsmId, _sig: MethodSignature) -> u32 {
    DISABLED_SITE - 1
}

/// Disabled sites fail without inspecting the supplied pointer.
#[cfg(not(feature = "interop"))]
pub fn calli_target(rt: &mut Runtime, _site: u32, _addr: u64) -> R<Value> {
    Err(unsupported(rt))
}

#[cfg(not(feature = "interop"))]
pub(crate) fn unsupported(rt: &mut Runtime) -> Value {
    throw(rt, "System.PlatformNotSupportedException", "Native interop is disabled in this build.")
}

#[cfg(not(feature = "interop"))]
pub(crate) fn delegate_pointer(rt: &mut Runtime, _d: &Value) -> R<u64> {
    Err(unsupported(rt))
}

#[cfg(not(feature = "interop"))]
pub(crate) fn delegate_for_pointer(rt: &mut Runtime, _p: u64, _ty: TypeId) -> R<Value> {
    Err(unsupported(rt))
}

fn throw(rt: &mut Runtime, type_name: &str, message: &str) -> Value {
    crate::bind::throw(rt, type_name, message)
}

fn op_value(f: impl Fn(&mut Runtime, &[Value]) -> R<Value> + 'static) -> Value {
    Value::Obj(alloc(NO_TYPE, ObjData::Op(Rc::new(f))))
}

#[cfg(feature = "interop")]
/// The forward thunk for lowered signature `sig` (one per signature).
pub(crate) fn thunk_for(rt: &mut Runtime, sig: &Signature) -> R<Rc<Thunk>> {
    if let Some(t) = rt.pinv.thunks.get(sig) {
        return Ok(t.clone());
    }
    match lumen_codegen::ffi::call_thunk(sig) {
        Ok(t) => {
            let t = Rc::new(t);
            rt.pinv.thunks.insert(sig.clone(), t.clone());
            Ok(t)
        }
        Err(e) => Err(throw(rt, "System.Runtime.InteropServices.MarshalDirectiveException", &format!("Cannot call native code with this signature: {e}"))),
    }
}

#[cfg(feature = "interop")]
/// Whether the methods of `asm` are callable through runtime marshalling
/// (`[assembly: DisableRuntimeMarshalling]` turns it off).
fn marshalling_mode(rt: &Runtime, asm: AsmId) -> Mode {
    let disabled = rt.ts.has_attribute(
        asm, cildec::Token::new(cildec::TableId::Assembly, 1),
        "System.Runtime.CompilerServices.DisableRuntimeMarshallingAttribute",
    );
    if disabled {
        Mode::Blittable
    } else {
        Mode::Full
    }
}

/// The callable value of `[DllImport]` method `m` of an application assembly, `None` for the
/// imports Lumen's natives serve (framework assemblies, `QCall`, `libSystem.Native`). The
/// library and entry point are bound on the first call; a failure throws then.
pub fn method_value(rt: &mut Runtime, m: MethodId) -> Option<Value> {
    let md = rt.ts.method(m);
    if rt.ts.is_framework(md.asm) {
        return None;
    }
    let (module, _) = rt.ts.universe.get(md.asm).pinvoke(md.rid)?;
    if module.eq_ignore_ascii_case("QCall") || module.starts_with("libSystem.") {
        return None;
    }
    #[cfg(not(feature = "interop"))]
    {
        // Defer the failure until the import is called, inside any IL handlers.
        Some(op_value(|rt, _| Err(unsupported(rt))))
    }
    #[cfg(feature = "interop")]
    {
        let bound: RefCell<Option<Rc<Stub>>> = RefCell::new(None);
        Some(op_value(move |rt, args| {
            let cached = bound.borrow().clone();
            let stub = match cached {
                Some(s) => s,
                None => {
                    let s = Rc::new(bind(rt, m)?);
                    *bound.borrow_mut() = Some(s.clone());
                    s
                }
            };
            call::invoke(rt, &stub, args)
        }))
    }
}

#[cfg(feature = "interop")]
/// Resolve the library, entry point and plan of import `m`.
fn bind(rt: &mut Runtime, m: MethodId) -> R<Stub> {
    let (asm_id, rid, sig, impl_flags, owner, name) = {
        let md = rt.ts.method(m);
        (md.asm, md.rid, md.sig().clone(), md.impl_flags, md.owner, md.name)
    };
    let asm = rt.ts.universe.get(asm_id).clone();
    let Some((module, entry)) = asm.pinvoke(rid) else { return rt.bad_program("not a P/Invoke method") };
    let flags = asm.pinvoke_flags(rid).unwrap_or(0);
    if !supported() {
        return Err(throw(rt, "System.DllNotFoundException", &format!("Unable to load DLL '{module}' or one of its dependencies: native libraries are not supported on this platform.")));
    }
    let dir = asm.path.as_deref().and_then(Path::parent).map(Path::to_path_buf);
    let lib = load_library(rt, dir.as_deref(), module)?;
    let entry = if entry.is_empty() { name } else { entry };
    let Some(target) = entry_names(entry, flags).iter().find_map(|n| lib.symbol(n)).filter(|p| !p.is_null()) else {
        return Err(throw(rt, "System.EntryPointNotFoundException", &format!("Unable to find an entry point named '{entry}' in DLL '{module}'.")));
    };
    let what = format!("{}::{name}", rt.ts.ty(owner).name);
    if impl_flags & METHOD_PRESERVE_SIG == 0 {
        return Err(throw(rt, "System.Runtime.InteropServices.MarshalDirectiveException", &format!("Cannot marshal {what}: PreserveSig = false is not supported.")));
    }
    let generic = GenericArgs { class: rt.ts.ty(owner).generic_args.clone(), method: Vec::new() };
    let mode = marshalling_mode(rt, asm_id);
    let plan = match plan::build(rt, asm_id, &sig, &generic, Some(rid), CharSet::of_pinvoke(flags), mode) {
        Ok(p) => p,
        Err(e) => return Err(throw(rt, "System.Runtime.InteropServices.MarshalDirectiveException", &format!("Cannot marshal {what}: {e}"))),
    };
    let thunk = thunk_for(rt, &plan.sig)?;
    Ok(Stub { target: target as u64, plan: Rc::new(plan), thunk, set_last_error: flags & IMPORT_SET_LAST_ERROR != 0 })
}

#[cfg(feature = "interop")]
/// The entry point names to try for `entry`: on Windows, without `ExactSpelling`, the
/// `CharSet` suffix too (`W` first for Unicode, after the plain name for ANSI).
fn entry_names(entry: &str, flags: u16) -> Vec<String> {
    if !cfg!(windows) || flags & IMPORT_EXACT_SPELLING != 0 {
        return vec![entry.to_string()];
    }
    match CharSet::of_pinvoke(flags) {
        CharSet::Unicode => vec![format!("{entry}W"), entry.to_string()],
        CharSet::Ansi => vec![entry.to_string(), format!("{entry}A")],
    }
}

#[cfg(feature = "interop")]
/// The file names .NET tries for library `name` on this platform.
fn library_candidates(name: &str) -> Vec<String> {
    let lower = name.to_ascii_lowercase();
    if cfg!(windows) {
        if lower.ends_with(".dll") || lower.ends_with(".exe") {
            return vec![name.to_string()];
        }
        return vec![format!("{name}.dll"), name.to_string()];
    }
    if name == "libc" {
        // As in CoreCLR's PAL: `libc` is the C library itself, not the `libc.so` linker script.
        return vec![if cfg!(target_vendor = "apple") {
            "/usr/lib/libc.dylib"
        } else if cfg!(target_os = "android") {
            "libc.so"
        } else {
            "libc.so.6"
        }
        .to_string()];
    }
    let suffix = if cfg!(target_vendor = "apple") { ".dylib" } else { ".so" };
    let has_suffix = lower.ends_with(suffix) || lower.contains(".so.");
    let file = Path::new(name).file_name().and_then(|f| f.to_str()).unwrap_or(name);
    let prefixed = |n: &str| match Path::new(name).parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(dir) => dir.join(format!("lib{n}")).to_string_lossy().into_owned(),
        None => format!("lib{n}"),
    };
    let mut out = Vec::new();
    if has_suffix {
        out.push(name.to_string());
        if !file.starts_with("lib") {
            out.push(prefixed(file));
        }
    } else {
        if !file.starts_with("lib") {
            out.push(prefixed(&format!("{file}{suffix}")));
        }
        out.push(format!("{name}{suffix}"));
        if !file.starts_with("lib") {
            out.push(prefixed(file));
        }
        out.push(name.to_string());
    }
    out
}

#[cfg(feature = "interop")]
/// Load library `name` for an assembly in `dir`: next to the assembly first, then from the system
/// search path. Libraries stay loaded for the life of the process.
fn load_library(rt: &mut Runtime, dir: Option<&Path>, name: &str) -> R<&'static lumen_os::dynlib::DynLib> {
    let key = format!("{}|{name}", dir.map(|d| d.to_string_lossy().into_owned()).unwrap_or_default());
    if let Some(&lib) = rt.pinv.libraries.get(&key) {
        return Ok(lib);
    }
    let lib = open_named_library(dir, name, 0).map_err(|why| throw(rt, "System.DllNotFoundException", &why))?;
    let lib: &'static lumen_os::dynlib::DynLib = Box::leak(Box::new(lib));
    rt.pinv.libraries.insert(key, lib);
    Ok(lib)
}

#[cfg(feature = "interop")]
fn open_named_library(dir: Option<&Path>, name: &str, flags: u32) -> Result<lumen_os::dynlib::DynLib, String> {
    let candidates = library_candidates(name);
    let mut paths: Vec<PathBuf> = Vec::new();
    let absolute = Path::new(name).is_absolute();
    // DllImportSearchPath.AssemblyDirectory is interpreted by the runtime.
    if let Some(d) = dir.filter(|_| !absolute && (flags == 0 || flags & 2 != 0)) {
        paths.extend(candidates.iter().map(|c| d.join(c)).filter(|p| p.is_file()));
    }
    paths.extend(candidates.iter().map(PathBuf::from));
    let mut first_error = None;
    for p in &paths {
        let path = p.to_string_lossy();
        #[cfg(windows)]
        let loaded = if flags & !2 != 0 {
            let search = flags & !2;
            // DLL_LOAD_DIR requires a fully qualified module path.
            if !p.is_absolute() && search == 0x100 {
                continue;
            }
            lumen_os::dynlib::DynLib::open_with_search(&path, if p.is_absolute() { search } else { search & !0x100 })
        } else {
            lumen_os::dynlib::DynLib::open(&path)
        };
        #[cfg(not(windows))]
        let loaded = lumen_os::dynlib::DynLib::open(&path);
        match loaded {
            Ok(lib) => return Ok(lib),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    let why = first_error.unwrap_or_default();
    let message = if cfg!(windows) {
        format!("Unable to load DLL '{name}' or one of its dependencies: The specified module could not be found. ({why})")
    } else {
        format!("Unable to load shared library '{name}' or one of its dependencies. ({why})")
    };
    Err(message)
}

#[cfg(feature = "interop")]
/// Open a library for NativeLibrary.Load[FromPath]. Explicit paths bypass
/// assembly-relative probing and the name variants used by DllImport.
pub(crate) fn load_explicit(rt: &mut Runtime, name: &str, caller: Option<AsmId>, flags: u32, required: bool) -> R<isize> {
    let lib = if !supported() {
        Err("Loading native libraries is unsupported on this target.".into())
    } else if let Some(asm) = caller {
        let dir = rt.ts.universe.get(asm).path.as_deref().and_then(Path::parent);
        open_named_library(dir, name, flags)
    } else {
        lumen_os::dynlib::DynLib::open(name)
    };
    match lib {
        Ok(lib) => {
            let handle = lib.as_raw() as usize;
            rt.pinv.explicit.entry(handle).or_default().push(lib);
            Ok(handle as isize)
        }
        Err(why) if required => Err(throw(rt, "System.DllNotFoundException", &why)),
        Err(_) => Ok(0),
    }
}

#[cfg(feature = "interop")]
pub(crate) fn symbol_explicit(rt: &mut Runtime, handle: usize, name: &str, required: bool) -> R<isize> {
    let address = rt.pinv.explicit.get(&handle)
        .and_then(|libs| libs.last())
        .and_then(|lib| lib.symbol(name))
        .map_or(0, |p| p as isize);
    if address == 0 && required {
        return Err(throw(rt, "System.EntryPointNotFoundException", &format!("Unable to find an entry point named '{name}'.")));
    }
    Ok(address)
}

#[cfg(feature = "interop")]
pub(crate) fn free_explicit(rt: &mut Runtime, handle: usize) -> R<()> {
    if handle == 0 {
        return Ok(());
    }
    let Some(libs) = rt.pinv.explicit.get_mut(&handle) else {
        return Err(throw(rt, "System.InvalidOperationException", "Invalid native library handle."));
    };
    let last = libs.pop();
    if libs.is_empty() {
        rt.pinv.explicit.remove(&handle);
    }
    drop(last);
    Ok(())
}

#[cfg(feature = "interop")]
/// Register an unmanaged `calli` site of `asm` (a translator call); its index for
/// [`calli_target`].
pub fn register_calli(rt: &mut Runtime, asm: AsmId, sig: MethodSignature) -> u32 {
    rt.pinv.callis.push(CalliSite { asm, sig, plan: None });
    rt.pinv.callis.len() as u32 - 1
}

#[cfg(feature = "interop")]
/// The callable value an unmanaged `calli` at `site` calls the native function at `addr` through.
pub fn calli_target(rt: &mut Runtime, site: u32, addr: u64) -> R<Value> {
    if addr == 0 {
        return rt.null_ref();
    }
    if let Some(v) = rt.pinv.calli_values.get(&(site, addr)) {
        return Ok(v.clone());
    }
    if !supported() {
        return Err(throw(rt, "System.PlatformNotSupportedException", "Calls to native code are not supported on this platform."));
    }
    let Some(s) = rt.pinv.callis.get(site as usize) else { return rt.bad_program("unknown calli site") };
    let (asm, sig, built) = (s.asm, s.sig.clone(), s.plan.clone());
    let plan = match built {
        Some(p) => p,
        None => {
            let p = match plan::build(rt, asm, &sig, &GenericArgs::default(), None, CharSet::Ansi, Mode::Blittable) {
                Ok(p) => Rc::new(p),
                Err(e) => return Err(throw(rt, "System.Runtime.InteropServices.MarshalDirectiveException", &format!("Cannot marshal an unmanaged function pointer call: {e}"))),
            };
            rt.pinv.callis[site as usize].plan = Some(p.clone());
            p
        }
    };
    let thunk = thunk_for(rt, &plan.sig)?;
    let stub = Rc::new(Stub { target: addr, plan, thunk, set_last_error: false });
    let v = op_value(move |rt, args| call::invoke(rt, &stub, args));
    rt.pinv.calli_values.insert((site, addr), v.clone());
    Ok(v)
}

#[cfg(feature = "interop")]
/// The access word of `SafeHandle.handle`.
pub(crate) fn safe_handle_field(rt: &mut Runtime) -> R<u32> {
    if let Some(a) = rt.pinv.safe_handle_aux {
        return Ok(a);
    }
    let r = rt.ts.known_type("System.Runtime.InteropServices.SafeHandle").and_then(|t| rt.ts.instance_field_auxes(t));
    let fields = rt.lift(r)?;
    let Some(&aux) = fields.get("handle") else { return rt.bad_program("SafeHandle has no handle field") };
    rt.pinv.safe_handle_aux = Some(aux);
    Ok(aux)
}

#[cfg(feature = "interop")]
/// A new `SafeHandle` of type `t` (its parameterless constructor run) owning `handle`.
pub(crate) fn new_safe_handle(rt: &mut Runtime, t: TypeId, handle: u64) -> R<Value> {
    let obj = rt.new_object(t)?;
    let ctor = rt.ts.ty(t).methods.iter().copied().find(|&m| {
        let md = rt.ts.method(m);
        md.is_ctor() && !md.is_static() && md.sig().params.is_empty()
    });
    let Some(ctor) = ctor else {
        return Err(throw(rt, "System.MissingMethodException", &format!("No parameterless constructor defined for type '{}'.", rt.ts.ty(t).name)));
    };
    let f = rt.method_value(ctor);
    rt.call_func(f, std::slice::from_ref(&obj))?;
    let aux = safe_handle_field(rt)?;
    if let Value::Obj(g) = &obj {
        crate::objects::write_field(g, aux, &Value::NInt(handle as i64));
    }
    Ok(obj)
}

/// The native size of type `t` (`Marshal.SizeOf`): a primitive's marshalled size, a struct's or
/// formatted class's native layout size.
pub(crate) fn native_size(rt: &mut Runtime, t: TypeId) -> Result<u32, String> {
    use crate::types::{Prim, TypeKind};
    if let Some(p) = rt.ts.prim_of_type(t) {
        return Ok(match p {
            Prim::Bool => 4,
            Prim::Char => 1,
            p => crate::types::Store::of_prim(p).size() as u32,
        });
    }
    match rt.ts.ty(t).kind {
        kind if kind.is_pointer() => Ok(8),
        TypeKind::Struct | TypeKind::Class => Ok(layout::layout_of(rt, t)?.size),
        _ => Err(format!("Type '{}' cannot be marshaled as an unmanaged structure; no meaningful size or offset can be computed.", rt.ts.ty(t).name)),
    }
}

#[cfg(all(test, feature = "interop"))]
mod tests {
    use super::*;

    #[test]
    fn library_names() {
        let c = library_candidates("steam_api64");
        if cfg!(windows) {
            assert_eq!(c, vec!["steam_api64.dll".to_string(), "steam_api64".to_string()]);
            assert_eq!(library_candidates("kernel32.dll"), vec!["kernel32.dll".to_string()]);
        } else if cfg!(target_vendor = "apple") {
            assert_eq!(c[0], "libsteam_api64.dylib");
        } else {
            assert_eq!(c, vec!["libsteam_api64.so", "steam_api64.so", "libsteam_api64", "steam_api64"]);
            assert_eq!(library_candidates("libopus.so.0"), vec!["libopus.so.0".to_string()]);
        }
    }

    #[test]
    fn entry_point_names() {
        assert_eq!(entry_names("lstrlen", 0x1 | 0x4), vec!["lstrlen".to_string()]);
        if cfg!(windows) {
            assert_eq!(entry_names("lstrlen", 0x4), vec!["lstrlenW".to_string(), "lstrlen".to_string()]);
            assert_eq!(entry_names("lstrlen", 0x2), vec!["lstrlen".to_string(), "lstrlenA".to_string()]);
        } else {
            assert_eq!(entry_names("lstrlen", 0x4), vec!["lstrlen".to_string()]);
        }
    }
}
