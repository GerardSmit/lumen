//! LLVM code generation for the functions of `lumen-codegen`: translates its SSA IR into LLVM IR
//! in a private LLVM context and serializes it as bitcode, or compiles it to native code with the
//! LLVM library loaded at run time. Printing text is an optional inspection step. No LLVM symbols
//! are linked into Lumen.
//!
//! Calls to import N use an external C function `lumen_import_N`. `SymbolAddr`
//! reads the address stored in the external slot `lumen_symbol_N`. A trap calls
//! `void lumen_trap(uint32_t)`, which must not return. ELF builds with line
//! tables use `void lumen_trap_at(uint32_t, const void *pc, const void *ra)`.
//! Front ends can lower
//! imports to indirect calls first, as the VM does for per-instance bindings.

mod abi;
mod api;
mod contract;
mod debug;
mod link;
mod start;
mod lower;
mod merge;
mod parts;
#[cfg(feature = "stream-macho")]
pub use parts::stream::BodyStream;
mod target;
#[cfg(test)]
mod tests;

use lumen_codegen::Function;
use api::*;
use std::collections::HashSet;
use std::ffi::{c_void, CStr, CString};
use std::ptr;

/// Basic blocks from which a function is optimized by near-linear passes only. Several
/// passes of the full pipelines are quadratic in the blocks, and generated code this long
/// is start-up code, such as the body of a source module.
const LARGE_FUNCTION: u32 = 1500;

/// The function that takes a double modulo 2^32.
const TO_INT32: &CStr = c"lumen_to_int32";

pub use contract::{Import, Unwind};
pub use target::TargetSpec;

/// One LLVM module. Its context, builder and all IR values stay on the creating thread.
pub struct Module {
    api: &'static Api,
    context: Context,
    raw: Mod,
    machine: Machine,
    /// How much work optimization and code generation do.
    level: Optimization,
    tuning: Option<target::Tuning>,
    #[cfg(feature = "loop-simd")]
    loop_simd: bool,
    contract: contract::Contract,
    source: Option<String>,
    // Signature and native-pointer arguments for previously defined local callees.
    locals: std::collections::BTreeMap<u32, (lumen_codegen::ir::Signature, abi::Abi)>,
    // Locals that other definitions may call before their own body exists.
    declared: std::collections::BTreeSet<u32>,
    words: lumen_codegen::opt::WordCalls,
}

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: execution engines take ownership of the module, but never its context.
        unsafe {
            if self.raw != Mod::NULL {
                (self.api.LLVMDisposeModule)(self.raw);
            }
            if self.machine != Machine::NULL {
                (self.api.LLVMDisposeTargetMachine)(self.machine);
            }
            (self.api.LLVMContextDispose)(self.context);
        }
    }
}

/// LLVM's writer returns an independent, immutable buffer. Keep it alive
/// while readers borrow its bytes, even after releasing the source context.
struct Output {
    api: &'static Api,
    raw: Buffer,
}

impl Output {
    fn bytes(&self) -> &[u8] {
        // SAFETY: this buffer owns all the bytes until Drop.
        unsafe {
            std::slice::from_raw_parts(
                (self.api.LLVMGetBufferStart)(self.raw).cast::<u8>(),
                (self.api.LLVMGetBufferSize)(self.raw),
            )
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the writer's buffer.
        unsafe { (self.api.LLVMDisposeMemoryBuffer)(self.raw) }
    }
}

/// Read bitcode eagerly into an existing context.
///
/// # Safety
/// `context` is live. The caller must link or dispose of the returned module.
unsafe fn parse(api: &Api, context: Context, bytes: &[u8]) -> Result<Mod, String> {
    // The eager reader finishes with the borrowed bytes before returning.
    // The last argument disables the trailing NUL requirement for bitcode.
    let buffer = (api.LLVMCreateMemoryBufferWithMemoryRange)(bytes.as_ptr().cast(), bytes.len(), c"lumen".as_ptr(), 0);
    let mut raw = Mod::NULL;
    let mut diagnostic = ptr::null_mut();
    let failed = (api.LLVMParseBitcodeInContext)(context, buffer, &mut raw, &mut diagnostic);
    (api.LLVMDisposeMemoryBuffer)(buffer);
    if failed != 0 { Err(message(api, diagnostic)) } else { Ok(raw) }
}

/// Optimization pipeline applied to the module before writing it or running it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Optimization {
    None,
    #[default]
    Speed,
    Size,
}

// Keep generated import slots and LLVM's intrinsic namespace unambiguous,
// including when an export table precedes a later definition.
fn public_symbol(symbol: &str) -> Result<CString, String> {
    if symbol.is_empty()
        || symbol.starts_with("llvm.")
        || symbol.starts_with("lumen_import_")
        || symbol.starts_with("lumen_local_")
        || symbol.starts_with("lumen_symbol_")
        || matches!(symbol, "lumen_trap" | "lumen_trap_at")
    {
        return Err(format!("invalid or reserved LLVM symbol {symbol:?}"));
    }
    CString::new(symbol).map_err(|_| "NUL in LLVM symbol".into())
}

impl Module {
    pub fn new(name: &str) -> Result<Self, String> {
        let api = api()?;
        let name = CString::new(name).map_err(|_| "NUL in LLVM module name")?;
        // SAFETY: LLVM copies the name and the new context is private to this module.
        unsafe {
            let context = (api.LLVMContextCreate)();
            let raw = (api.LLVMModuleCreateWithNameInContext)(name.as_ptr(), context);
            Ok(Self {
                api,
                context,
                raw,
                machine: Machine::NULL,
                level: Optimization::default(),
                tuning: None,
                locals: Default::default(),
                declared: Default::default(),
                words: Default::default(),
                contract: Default::default(),
                source: None,
                #[cfg(feature = "loop-simd")]
                loop_simd: false,
            })
        }
    }

    /// Allow independent f32 loop recurrences and guarded contiguous f64
    /// operations to use register vectors on supported targets.
    /// Use with an optimizing pipeline to fold lane extracts and shuffles.
    #[cfg(feature = "loop-simd")]
    pub fn enable_loop_simd(&mut self) {
        self.loop_simd = true;
    }

    /// Whether this module opts into loop vectors and its target can execute them.
    #[cfg(feature = "loop-simd")]
    pub fn loop_vectors(&self) -> bool { self.loop_simd && self.register_vectors() }

    /// Add a function with the specified external symbol. As for the native backends,
    /// the front end chooses pointer width and is responsible for target data layouts.
    pub fn define(&mut self, symbol: &str, function: &Function) -> Result<(), String> {
        self.define_with_pointer_params(symbol, function, &[])
    }

    /// Like [`Self::define`], with selected I64 address arguments exposed
    /// as native C pointers. LLVM chooses their ABI width on each target.
    /// The caller still supplies a valid allocation for every memory access.
    pub fn define_with_pointer_params(
        &mut self,
        symbol: &str,
        function: &Function,
        indices: &[usize],
    ) -> Result<(), String> {
        self.define_with_frame(symbol, function, indices, 0)
    }

    /// Like [`Self::define_with_pointer_params`]. If `frame_bytes` is nonzero
    /// the last I64 argument is supplied by a private, eight-byte aligned
    /// stack allocation. It is absent from the external signature. As with
    /// any stack address, the front end must prevent out-of-bounds accesses
    /// and references escaping the call.
    pub fn define_with_frame(
        &mut self,
        symbol: &str,
        function: &Function,
        indices: &[usize],
        frame_bytes: u32,
    ) -> Result<(), String> {
        let abi = abi::Abi { pointers: indices.to_vec(), ..Default::default() };
        lower::define(self, public_symbol(symbol)?, function.clone(), &abi, frame_bytes, None)
    }

    /// Supply a module-local body for an import before defining its callers.
    /// The signature used by `import_function` excludes the private frame.
    /// Pointer arguments are I64 in shared SSA and native pointers in LLVM.
    /// Each (first, count) in `values` identifies the lanes of one by-value
    /// aggregate. On SIMD targets they may share a vector register.
    pub fn define_local(
        &mut self,
        id: u32,
        function: &Function,
        indices: &[usize],
        values: &[(usize, usize)],
        frame_bytes: u32,
        no_inline: bool,
    ) -> Result<(), String> {
        self.define_local_owned(id, function.clone(), indices, values, frame_bytes, no_inline)
    }

    /// Like [`Self::define_local`], consuming a completed body so lowering can
    /// edit it in place without keeping another copy of its SSA graph alive.
    pub fn define_local_owned(
        &mut self,
        id: u32,
        function: Function,
        indices: &[usize],
        values: &[(usize, usize)],
        frame_bytes: u32,
        no_inline: bool,
    ) -> Result<(), String> {
        if id >= lumen_codegen::atomics::ADD32 || self.contract.functions.contains_key(&id) {
            return Err(format!("reserved LLVM import id {id}"));
        }
        let name = CString::new(format!("lumen_local_{id}")).unwrap();
        let mut sig = function.sig.clone();
        if frame_bytes != 0 {
            sig.params.pop();
        }
        let abi = abi::Abi::private(self, &sig, indices, values)?;
        let known = self.locals.get(&id);
        if known.is_some_and(|(sig, _)| !self.declared.contains(&id) || *sig != function.sig) {
            return Err(format!("duplicate LLVM local id {id}"));
        }
        // Make the checked signature available to a self call during lowering.
        // The function is already present in LLVM by the time calls are built.
        self.locals.insert(id, (sig, abi.clone()));
        if let Err(why) = lower::define(self, name, function, &abi, frame_bytes, Some(no_inline)) {
            self.locals.remove(&id);
            self.declared.remove(&id);
            return Err(why);
        }
        self.declared.remove(&id);
        Ok(())
    }

    /// A private definition only called through direct imports of its original
    /// signature. Its physical representation is shared by all those calls.
    pub fn declare_scalar(&mut self, id: u32, f: &mut Function) -> Result<(), String> {
        f.resolve_aliases();
        lumen_codegen::verify::verify(f)?;
        self.words.specialize(id, f);
        self.declare_local(id, &f.sig)
    }

    /// Let functions defined before the numeric local `id` call it.
    pub fn declare_local(&mut self, id: u32, sig: &lumen_codegen::ir::Signature) -> Result<(), String> {
        if id >= lumen_codegen::atomics::ADD32 || self.contract.functions.contains_key(&id) || self.locals.contains_key(&id) {
            return Err(format!("reserved LLVM local id {id}"));
        }
        let abi = abi::Abi::private(self, sig, &[], &[])?;
        lower::declare(self, &CString::new(format!("lumen_local_{id}")).unwrap(), sig, &abi);
        self.locals.insert(id, (sig.clone(), abi));
        self.declared.insert(id);
        Ok(())
    }

    /// Let functions call the local `id`, with native pointers at `pointers`, whether its body came already or
    /// follows. [`Self::define_local`] must get the same pointers.
    pub fn expect_local(&mut self, id: u32, sig: &lumen_codegen::ir::Signature, pointers: &[usize]) -> Result<(), String> {
        if let Some((known, abi)) = self.locals.get(&id) {
            return if known == sig && abi.pointers == pointers { Ok(()) } else { Err(format!("LLVM local {id} has another signature")) };
        }
        if id >= lumen_codegen::atomics::ADD32 || self.contract.functions.contains_key(&id) {
            return Err(format!("reserved LLVM local id {id}"));
        }
        let abi = abi::Abi::private(self, sig, pointers, &[])?;
        lower::declare(self, &CString::new(format!("lumen_local_{id}")).unwrap(), sig, &abi);
        self.locals.insert(id, (sig.clone(), abi));
        self.declared.insert(id);
        Ok(())
    }

    /// Exported definitions, excluding imports, private helpers and intrinsics.
    pub fn functions(&self) -> Vec<String> {
        let mut names = Vec::new();
        // SAFETY: LLVM owns the list and names, copied here before the module
        // can be changed or dropped.
        unsafe {
            let mut f = (self.api.LLVMGetFirstFunction)(self.raw);
            while f != Val::NULL {
                if (self.api.LLVMIsDeclaration)(f) == 0 && (self.api.LLVMGetLinkage)(f) == 0 {
                    let mut len = 0;
                    let p = (self.api.LLVMGetValueName2)(f, &mut len);
                    if len > 0 {
                        let name = std::slice::from_raw_parts(p.cast::<u8>(), len);
                        names.push(String::from_utf8_lossy(name).into_owned());
                    }
                }
                f = (self.api.LLVMGetNextFunction)(f);
            }
        }
        names
    }

    // The initializer must be an LLVM constant in this module's context.
    unsafe fn constant_global(&self, name: &CStr, init: Val) -> Val {
        let api = self.api;
        let global = (api.LLVMAddGlobal)(self.raw, (api.LLVMTypeOf)(init), name.as_ptr());
        (api.LLVMSetInitializer)(global, init);
        (api.LLVMSetGlobalConstant)(global, 1);
        global
    }

    /// Publish an array of C `{const char *name, void (*entry)(void)}` pairs
    /// ending in two nulls. Entries keep their own function signatures. This
    /// lets a static or dynamic linker resolve them without an LLVM runtime.
    pub fn export_table(&mut self, symbol: &str) -> Result<(), String> {
        let symbol = public_symbol(symbol)?;
        let api = self.api;
        // SAFETY: all constants and globals are owned by this context. Each
        // pair consists of two opaque pointers in the target's C layout.
        unsafe {
            if self.contract.reserved(&symbol)
                || (api.LLVMGetNamedGlobal)(self.raw, symbol.as_ptr()) != Val::NULL
                || (api.LLVMGetNamedFunction)(self.raw, symbol.as_ptr()) != Val::NULL
            {
                return Err("duplicate LLVM export table symbol".into());
            }
            let mut rows = Vec::new();
            let pair = |name, entry| {
                (api.LLVMConstStructInContext)(self.context, [name, entry].as_mut_ptr(), 2, 0)
            };
            let mut f = (api.LLVMGetFirstFunction)(self.raw);
            while f != Val::NULL {
                if (api.LLVMIsDeclaration)(f) == 0 && (api.LLVMGetLinkage)(f) == 0 {
                    let mut len = 0;
                    let text = (api.LLVMGetValueName2)(f, &mut len);
                    let len = u32::try_from(len).map_err(|_| "LLVM function name too long")?;
                    let init = (api.LLVMConstStringInContext)(self.context, text, len, 0);
                    let name = self.constant_global(c"", init);
                    (api.LLVMSetLinkage)(name, 9); // LLVMPrivateLinkage
                    rows.push(pair(name, f));
                }
                f = (api.LLVMGetNextFunction)(f);
            }
            let null = (api.LLVMConstNull)((api.LLVMPointerTypeInContext)(self.context, 0));
            let end = pair(null, null);
            rows.push(end);
            let table =
                (api.LLVMConstArray2)((api.LLVMTypeOf)(end), rows.as_mut_ptr(), rows.len() as u64);
            let var = self.constant_global(&symbol, table);
            if self.contract.elf {
                let section = CString::new(format!(".rodata.{}", symbol.to_string_lossy())).unwrap();
                (api.LLVMSetSection)(var, section.as_ptr());
            }
            if self.target().is_some_and(|t| t.contains("windows")) {
                (api.LLVMSetDLLStorageClass)(var, 2); // LLVMDLLExportStorageClass
            }
        }
        Ok(())
    }

    /// LLVM's verifier, in addition to the Lumen verifier run by `define`.
    pub fn verify(&self) -> Result<(), String> {
        let mut diagnostic = ptr::null_mut();
        // SAFETY: raw belongs to this context. LLVMReturnStatusAction = 2 avoids aborting.
        unsafe {
            let failed = (self.api.LLVMVerifyModule)(self.raw, 2, &mut diagnostic);
            let text = message(self.api, diagnostic);
            if failed != 0 {
                return Err(format!("LLVM verification failed: {text}"));
            }
        }
        Ok(())
    }

    unsafe fn run_passes(&mut self, pipeline: &CStr) -> Result<(), String> {
        // A null machine selects target-independent optimizations. LLVMGetErrorMessage consumes
        // the error and returns an owned message.
        let options = (self.api.LLVMCreatePassBuilderOptions)();
        let error = (self.api.LLVMRunPasses)(self.raw, pipeline.as_ptr(), self.machine, options);
        (self.api.LLVMDisposePassBuilderOptions)(options);
        if error == Error::NULL { return Ok(()); }
        let ptr = (self.api.LLVMGetErrorMessage)(error);
        let text = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        (self.api.LLVMDisposeErrorMessage)(ptr);
        Err(format!("LLVM optimization failed: {text}"))
    }

    pub fn optimize(&mut self, level: Optimization) -> Result<(), String> {
        self.verify()?;
        self.optimize_verified(level)
    }

    /// Partition planning also verifies its input. Avoid repeating that walk
    /// when the plan keeps the original module intact.
    fn optimize_verified(&mut self, level: Optimization) -> Result<(), String> {
        self.set_level(level)?;
        let pipeline = match level {
            Optimization::None => return Ok(()),
            Optimization::Speed => c"default<O3>",
            Optimization::Size => c"default<Oz>",
        };
        // SAFETY: the module is verified. Passes over whole modules can remove functions, so no handle is kept
        // across those.
        unsafe {
            let api = self.api;
            let (skip, keep) = (self.kind("optnone"), self.kind("noinline"));
            for f in self.definitions() {
                if (api.LLVMCountBasicBlocks)(f) > LARGE_FUNCTION {
                    self.mark(f, skip);
                    self.mark(f, keep);
                }
            }
            let convert = (api.LLVMGetNamedFunction)(self.raw, TO_INT32.as_ptr());
            if convert != Val::NULL { self.mark(convert, keep); }
            self.run_passes(pipeline)?;
            let large: HashSet<*mut c_void> = self.definitions().into_iter().filter(|&f| self.marked(f, skip)).map(|f| f.0).collect();
            // The passes remove it when nothing calls it any more.
            let convert = (api.LLVMGetNamedFunction)(self.raw, TO_INT32.as_ptr());
            if convert != Val::NULL {
                let mut callers = HashSet::new();
                parts::uses(api, convert, &mut |f, _| callers.extend(f.map(|f| f.0).filter(|f| !large.contains(f))));
                (api.LLVMRemoveEnumAttributeAtIndex)(convert, u32::MAX, keep);
                self.mark(convert, self.kind("alwaysinline"));
                self.run_passes(c"always-inline")?;
                self.run_on(&callers, c"function(instcombine<no-verify-fixpoint>,simplifycfg,early-cse)")?;
            }
            self.run_on(&large, c"function(simplifycfg,sroa,early-cse<memssa>,instcombine<no-verify-fixpoint>,simplifycfg,adce)")?;
            if convert != Val::NULL { self.run_passes(c"globaldce")?; }
        }
        self.verify()
    }

    unsafe fn kind(&self, name: &str) -> u32 { (self.api.LLVMGetEnumAttributeKindForName)(name.as_ptr().cast(), name.len()) }

    unsafe fn mark(&self, f: Val, kind: u32) {
        (self.api.LLVMAddAttributeAtIndex)(f, u32::MAX, (self.api.LLVMCreateEnumAttribute)(self.context, kind, 0));
    }

    unsafe fn marked(&self, f: Val, kind: u32) -> bool { (self.api.LLVMGetEnumAttributeAtIndex)(f, u32::MAX, kind) != Attr::NULL }

    /// The functions with a body.
    unsafe fn definitions(&self) -> Vec<Val> {
        let mut out = Vec::new();
        let mut f = (self.api.LLVMGetFirstFunction)(self.raw);
        while f != Val::NULL {
            if (self.api.LLVMIsDeclaration)(f) == 0 { out.push(f); }
            f = (self.api.LLVMGetNextFunction)(f);
        }
        out
    }

    /// Run function passes on `chosen` and on nothing else: LLVM leaves out what is marked `optnone`. The
    /// chosen ones lose that mark.
    unsafe fn run_on(&mut self, chosen: &HashSet<*mut c_void>, pipeline: &CStr) -> Result<(), String> {
        if chosen.is_empty() { return Ok(()); }
        let (skip, keep, always) = (self.kind("optnone"), self.kind("noinline"), self.kind("alwaysinline"));
        let mut held = Vec::new();
        for f in self.definitions() {
            if chosen.contains(&f.0) {
                (self.api.LLVMRemoveEnumAttributeAtIndex)(f, u32::MAX, skip);
            } else if !self.marked(f, skip) && !self.marked(f, always) {
                let free = !self.marked(f, keep);
                if free { self.mark(f, keep); }
                self.mark(f, skip);
                held.push((f, free));
            }
        }
        let result = self.run_passes(pipeline);
        for (f, free) in held {
            (self.api.LLVMRemoveEnumAttributeAtIndex)(f, u32::MAX, skip);
            if free { (self.api.LLVMRemoveEnumAttributeAtIndex)(f, u32::MAX, keep); }
        }
        result
    }

    /// Version of the dynamically loaded producer, independent of rustc.
    pub fn llvm_version(&self) -> (u32, u32, u32) {
        let (mut major, mut minor, mut patch) = (0, 0, 0);
        // SAFETY: all three outputs are writable unsigned integers.
        unsafe { (self.api.LLVMGetVersion)(&mut major, &mut minor, &mut patch) };
        (major, minor, patch)
    }

    /// Standard LLVM bitcode, suitable for feeding directly to Clang or LTO.
    pub fn bitcode(&self) -> Result<Vec<u8>, String> {
        self.verify()?;
        Ok(self.bitcode_verified().bytes().to_vec())
    }

    fn bitcode_verified(&self) -> Output {
        // SAFETY: the module was verified and the writer returns an owned buffer.
        let raw = unsafe { (self.api.LLVMWriteBitcodeToMemoryBuffer)(self.raw) };
        Output { api: self.api, raw }
    }

    pub fn ir(&self) -> Result<String, String> {
        self.verify()?;
        // SAFETY: LLVMPrintModuleToString returns a newly allocated LLVM message.
        unsafe {
            Ok(message(
                self.api,
                (self.api.LLVMPrintModuleToString)(self.raw),
            ))
        }
    }

    /// Read trusted LLVM bitcode into a fresh context. LLVM's reader is not a sandbox.
    pub fn from_bitcode(bytes: &[u8]) -> Result<Self, String> {
        let module = Self::read_bitcode(bytes)?;
        module.verify()?;
        Ok(module)
    }

    /// The stream holds immutable bytes from a verified module in this
    /// same library. Only those bytes may skip the second verifier walk.
    fn read_bitcode(bytes: &[u8]) -> Result<Self, String> {
        let api = api()?;
        // SAFETY: the new context stays alive until its module is dropped.
        unsafe {
            let context = (api.LLVMContextCreate)();
            let raw = parse(api, context, bytes).map_err(|why| {
                (api.LLVMContextDispose)(context);
                format!("invalid or incompatible LLVM bitcode: {why}")
            })?;
            let module = Self {
                api,
                context,
                raw,
                machine: Machine::NULL,
                level: Optimization::default(),
                tuning: None,
                locals: Default::default(),
                declared: Default::default(),
                words: Default::default(),
                contract: Default::default(),
                source: None,
                #[cfg(feature = "loop-simd")]
                loop_simd: false,
            };
            Ok(module)
        }
    }

    /// Compile for the current host. The engine owns executable memory until dropped.
    pub fn jit(mut self) -> Result<Jit, String> {
        self.verify()?;
        target::initialize(self.api);
        if let Some(triple) = self.target() {
            if triple != self.host_triple() {
                return Err(format!(
                    "cannot JIT LLVM target {triple} on {}",
                    self.host_triple()
                ));
            }
        }
        let mut engine = Engine::NULL;
        let mut diagnostic = ptr::null_mut();
        let raw = std::mem::replace(&mut self.raw, Mod::NULL);
        // SAFETY: LLVM's engine builder takes ownership of raw, even on failure. The
        // module's context remains alive until the resulting engine has been disposed.
        unsafe {
            if (self.api.LLVMCreateJITCompilerForModule)(&mut engine, raw, 3, &mut diagnostic) != 0
            {
                return Err(format!("LLVM JIT: {}", message(self.api, diagnostic)));
            }
        }
        Ok(Jit {
            module: self,
            engine,
        })
    }
}

/// A host-compiled LLVM module.
pub struct Jit {
    module: Module,
    engine: Engine,
}

impl Jit {
    /// Returns an address valid only as long as this engine is alive. The caller must
    /// check the signature before calling through it.
    pub fn address(&self, name: &str) -> Option<usize> {
        let name = CString::new(name).ok()?;
        // SAFETY: the engine owns its module and the name lives across lookup.
        let addr = unsafe { (self.module.api.LLVMGetFunctionAddress)(self.engine, name.as_ptr()) };
        (addr != 0).then_some(addr as usize)
    }
}

impl Drop for Jit {
    fn drop(&mut self) {
        // SAFETY: disposes the engine and its module before the context is released.
        unsafe { (self.module.api.LLVMDisposeExecutionEngine)(self.engine) }
    }
}
