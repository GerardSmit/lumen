//! LLVM compilation shared by every `Lang` with a JIT spec. Reuse the AOT
//! translator: parameter guards seed unboxed numbers, integers and booleans;
//! dynamic operations retain the language's helpers and VM exits.
//!
//! A compiled body has exactly the normal one-frame native ABI. Instead of
//! embedding addresses, it finds its import table through frame.chunk. This
//! also works for direct calls, multiple instances of a module and recursion.
//! The table belongs to the installed code, never to the LLVM module.

use super::{aot, hint, layout, translate, ProtoJit};
use crate::bytecode::{Lang, Proto};
use crate::exec::native::PTR_MEM;
use lumen_codegen::llvm::{Jit, Module, Optimization, TargetSpec};
use lumen_codegen::opt::{optimize_verified, OptLevel};
use lumen_codegen::{AliasClass, Function, InstData, MemKind};
use lumen_common::sha::{Digest as _, Sha256};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{c_char, CStr};
use std::hash::Hash;
use std::mem::offset_of;
use std::rc::Rc;

pub(super) mod calls;
mod kernel;
mod record;
#[cfg(feature = "aot-dynamic-lowering")]
pub mod dynamic;
pub(super) mod scalar;
pub(super) mod stats;

pub use calls::KernelCalls;
pub use stats::{set_stats, stats, Stats};
pub use kernel::{Kernel, KernelOp, KernelType};
#[cfg(feature = "aot-lowering")]
pub use scalar::managed::ManagedOp;
#[cfg(feature = "aot-map-lowering")]
pub use scalar::managed::{MapMethod, MapOp};
#[cfg(feature = "aot-list-lowering")]
pub use scalar::managed::ListOp;
#[cfg(feature = "aot-suspension")]
pub use scalar::managed::{ResumeBody, ResumeOp};
#[cfg(feature = "aot-control")]
pub use scalar::managed::{CaughtReturn, ManagedBody, ControlOp};
pub use scalar::numeric::{NumericBody, NumericInit, NumericOp, NumericTarget};
#[cfg(feature = "aot-builtins")]
pub use scalar::numeric::Builtin;
#[cfg(feature = "aot-stream")]
pub use scalar::stream::Writer;
#[cfg(all(feature = "aot-stream", feature = "aot-integers"))]
pub use scalar::stream::Integer;
#[cfg(feature = "aot-integers")]
pub use scalar::integer::WrappingOp;
use scalar::numeric::ImportKind;
pub use record::{RecordLayout, RecordOp};

/// A module can contain prototypes from more than one language. Identical
/// bodies share code, but each prototype has independent bindings.
pub struct Compiler {
    module: Module,
    pointer_alignment: u32,
    closed: bool,
    #[cfg(feature = "aot-lowering")]
    managed: Option<bool>,
    /// Numeric C wrappers requested for a dynamic program, with their arity.
    #[cfg(feature = "aot-dynamic-lowering")]
    dynamic_exports: Vec<(String, usize)>,
    /// The optional runtime features the lowered dynamic program calls into.
    #[cfg(feature = "aot-dynamic-lowering")]
    runtime_features: std::collections::BTreeSet<&'static str>,
    #[cfg(feature = "aot-suspension")]
    suspension: Option<u32>,
    #[cfg(feature = "aot-suspension")]
    wake_input: Option<usize>,
    #[cfg(feature = "aot-lowering")]
    guarded: bool,
    max_depth: Option<u32>,
    module_id: Option<u32>,
    emit_initializer: bool,
    pub initializers: Vec<String>,
    literals: BTreeMap<Vec<u8>, (u32, u32)>,
    #[cfg(feature = "aot-stream")]
    stream: Option<scalar::stream::Bindings>,
    /// Proven maximum number of active source-level frames in a closed
    /// numeric call graph. Excludes SDK calls and backend libcalls.
    pub max_frames: Option<u32>,
    native: std::collections::BTreeMap<String, (u32, ImportKind, bool)>,
    opt: Optimization,
    function: Option<String>,
    params: Option<Vec<lumen_codegen::Type>>,
    record: Option<RecordLayout>,
    /// Symbol and IR signature of a requested standalone function.
    /// The first [`Self::record_parameter_count`] I64s are C pointers.
    pub exported: Option<(String, lumen_codegen::Signature)>,
    /// Pointer parameters of an exported function and their C storage layout.
    pub pointer_params: BTreeMap<usize, String>,
    symbols: BTreeSet<String>,
    pub skipped: Vec<(String, String)>,
    pub compiled: usize,
    /// Number of managed call sites with a guarded, unboxed LLVM target.
    pub direct_calls: usize,
    next_local: u32,
    pub guarded_params: usize,
}

// VM offsets and pointer widths are fixed by the Rust build. Record the
// corresponding triple and data layout in both bitcode and objects.
fn host_module() -> Result<Module, String> {
    let mut m = Module::new("lumen")?;
    m.set_target(&m.host_triple())?;
    Ok(m)
}

impl Compiler {
    pub fn new(opt: Optimization) -> Result<Self, String> {
        Ok(Self::with_module(opt, host_module()?, None))
    }

    /// Compile one self-contained numeric function with a plain C ABI.
    /// No VM layout is embedded. Without a target the bitcode is portable.
    pub fn for_function(
        opt: Optimization,
        name: &str,
        target: Option<TargetSpec<'_>>,
    ) -> Result<Self, String> {
        let mut m = Module::new("lumen")?;
        if let Some(spec) = target {
            m.set_target_spec(spec)?;
            #[cfg(feature = "llvm-loop-simd")]
            if opt != Optimization::None {
                m.enable_loop_simd();
            }
        }
        Ok(Self::with_module(opt, m, Some(name.to_string())))
    }

    /// Select a freestanding ELF module. Console adapters promise that
    /// record and kernel storage starts on at least a four-byte boundary.
    /// Individual fields may have less alignment, based on their offsets.
    pub fn set_console_abi(&mut self) -> Result<(), String> {
        if !self.standalone() || self.compiled != 0 {
            return Err("select the console ABI before adding standalone exports".into());
        }
        self.pointer_alignment = 4;
        self.module.freestanding_elf();
        Ok(())
    }

    /// Retain the prototype's source locations in the development object.
    pub fn set_source_file(&mut self, file: &str) -> Result<(), String> {
        if !self.standalone() {
            return Err("console line tables require a standalone function".into());
        }
        self.module.line_tables(file)
    }

    pub fn standalone(&self) -> bool {
        self.function.is_some()
    }

    /// Set the C caller's parameter types before adding a standalone export.
    /// This never modifies prototype guards or hosted VM compilation.
    pub fn set_standalone_params(
        &mut self,
        params: Vec<lumen_codegen::Type>,
    ) -> Result<(), String> {
        if !self.standalone() || self.exported.is_some() {
            return Err("parameter types require a pending standalone export".into());
        }
        self.params = Some(params);
        Ok(())
    }

    /// Bind the first explicit argument to a borrowed array of named doubles.
    /// Explicit scalar parameter types apply to any remaining arguments.
    pub fn set_standalone_record(&mut self, names: Vec<String>) -> Result<(), String> {
        self.set_standalone_records(names, 1)
    }

    /// Bind leading arguments to borrowed arrays with the same field layout.
    /// Two arguments can refer to the same storage. A call cannot retain them.
    pub fn set_standalone_records(
        &mut self,
        names: Vec<String>,
        count: usize,
    ) -> Result<(), String> {
        if !self.standalone() || self.exported.is_some() {
            return Err("record fields require a pending standalone export".into());
        }
        self.record = Some(RecordLayout::new(names, count)?);
        Ok(())
    }

    pub fn record_parameter_count(&self) -> usize {
        self.record.as_ref().map_or(0, |layout| layout.params)
    }

    pub fn record_parameter(&self) -> bool {
        self.record.is_some()
    }

    /// Does this prototype need the frontend's record metadata?
    pub fn wants_record(&self, name: &str) -> bool {
        self.record_parameter() && self.wants_function(name)
    }

    /// Does this standalone export select this qualified or short name?
    pub fn wants_function(&self, name: &str) -> bool {
        self.function.as_deref()
            .is_some_and(|target| target == name || name.rsplit("::").next() == Some(target))
    }

    fn export_symbol<'a>(&self, name: &'a str) -> Result<&'a str, String> {
        if self.exported.is_some() {
            return Err(format!("ambiguous LLVM function {:?}", self.function.as_deref().unwrap_or(name)));
        }
        let symbol = name.rsplit("::").next().unwrap_or_default();
        if symbol.is_empty()
            || !symbol.bytes().enumerate().all(|(i, b)| {
                b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
            })
        {
            // Some compilers generate entry point names such as <Main>$.
            // A multi-export program immediately renames this private staging
            // symbol to its explicitly checked C name before linking.
            if self.module_id.is_some() {
                return Ok("lumen_staged_export");
            }
            return Err(format!("invalid C export name {symbol:?}"));
        }
        Ok(symbol)
    }

    fn with_module(opt: Optimization, module: Module, function: Option<String>) -> Self {
        Self {
            module,
            opt,
            function,
            params: None,
            record: None,
            exported: None,
            pointer_params: BTreeMap::new(),
            symbols: BTreeSet::new(),
            skipped: Vec::new(),
            compiled: 0,
            direct_calls: 0,
            next_local: 0,
            pointer_alignment: 1,
            closed: false,
            #[cfg(feature = "aot-lowering")]
            managed: None,
            #[cfg(feature = "aot-dynamic-lowering")]
            dynamic_exports: vec![],
            #[cfg(feature = "aot-dynamic-lowering")]
            runtime_features: Default::default(),
            #[cfg(feature = "aot-suspension")]
            suspension: None,
            #[cfg(feature = "aot-suspension")]
            wake_input: None,
            #[cfg(feature = "aot-lowering")]
            guarded: false,
            max_depth: None,
            module_id: None,
            emit_initializer: false,
            initializers: vec![],
            literals: BTreeMap::new(),
            #[cfg(feature = "aot-stream")]
            stream: None,
            max_frames: None,
            native: Default::default(),
            guarded_params: 0,
        }
    }

    /// Include a single prototype. Unsupported bytecode remains eligible for
    /// the interpreter exactly as it does for the other native backend.
    pub fn add<L: Lang>(&mut self, lang: &L, p: &Proto<L>) -> Result<(), String> {
        self.add_with_params(lang, p, 0..usize::from(p.nparams))
    }

    /// Select the user parameters of a standalone C signature. Reading an
    /// implicit receiver or an uninitialized local makes the export fail.
    /// VM functions always retain their full frame.
    pub fn add_with_params<L: Lang>(
        &mut self,
        lang: &L,
        p: &Proto<L>,
        params: std::ops::Range<usize>,
    ) -> Result<(), String> {
        self.add_with_fields(lang, p, params, 0, |_, _| None)
    }

    /// Like [`Self::add_with_params`], with a resolver for field operations on
    /// plain numeric records. Only used for an explicit standalone binding.
    /// `mask` is the accepted nonzero parameter guard, or zero for untyped
    /// parameters only. A frontend must reject getters, conversions, and
    /// any other operation requiring a runtime by returning `None`.
    pub fn add_with_fields<L: Lang>(
        &mut self,
        lang: &L,
        p: &Proto<L>,
        params: std::ops::Range<usize>,
        mask: u64,
        access: impl Fn(&crate::bytecode::Insn, &RecordLayout) -> Option<RecordOp>,
    ) -> Result<(), String> {
        if let Some(name) = &self.function {
            if !self.wants_function(&p.name) {
                return Ok(());
            }
            let symbol = self.export_symbol(&p.name)?;
            let binding = self.record.as_ref().map(|layout| record::Binding {
                layout,
                mask,
                access: &access,
            });
            let f = scalar::lower(lang, p, params, self.params.as_deref(), binding.as_ref(), None)
                .map_err(|why| {
                    super::log_with(|| p.disassemble());
                    format!("cannot export {name}: {why}")
                })?;
            if let Some(binding) = binding {
                let pointers: Vec<_> = (0..binding.layout.params).collect();
                for &index in &pointers {
                    self.pointer_params.insert(index, "F64*".into());
                }
                let aligned: Vec<_> = pointers.iter().map(|&i| (i, self.pointer_alignment)).collect();
                self.module.define_aligned(symbol, &f, &aligned, 0)?;
            } else {
                self.module.define(symbol, &f)?;
            }
            self.exported = Some((symbol.to_owned(), f.sig));
            self.compiled += 1;
            return Ok(());
        }
        self.add_vm(lang, p, KernelCalls::default())
    }

    /// Include a VM method with language-proven, guarded numeric callees.
    pub fn add_hosted<L: Lang>(&mut self, lang: &mut L, p: &Proto<L>) -> Result<(), String> {
        if self.standalone() {
            return Err("a hosted VM function cannot be a standalone export".into());
        }
        let calls = lang.llvm_calls(p);
        self.add_vm(lang, p, calls)
    }

    fn add_vm<L: Lang>(&mut self, lang: &L, p: &Proto<L>, calls: KernelCalls) -> Result<(), String> {
        let (func, rest, symbol) = match prepare(lang, p, &calls, false) {
            Ok(unit) => unit,
            Err(e) => {
                self.skipped.push((p.name.to_string(), e));
                return Ok(());
            }
        };
        if !self.symbols.contains(&symbol) {
            let sites = calls.len();
            define::<L>(&mut self.module, func, &rest, &symbol, self.opt, calls, &mut self.next_local)?;
            self.direct_calls += sites;
            self.symbols.insert(symbol);
        }
        self.guarded_params += p.param_guards().iter().filter(|&&m| m != 0).count();
        self.compiled += 1;
        Ok(())
    }

    /// Include a root and every nested function, even ones never called.
    pub fn tree<L: Lang>(&mut self, lang: &L, root: &Rc<Proto<L>>) -> Result<(), String> {
        for p in aot::tree(root) {
            self.add(lang, &p)?;
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<Module, String> {
        if self.compiled == 0 {
            if let Some(name) = self.function {
                let short = name.rsplit("::").next().unwrap_or_default();
                if let Some((_, why)) = self.skipped.iter().find(|(n, _)| n == &name || n == short)
                {
                    return Err(format!("cannot export {name}: {why}"));
                }
                return Err(format!("no translatable function named {name:?}"));
            }
            let why = self
                .skipped
                .first()
                .map_or("no shared bytecode functions in this input", |(_, why)| {
                    why.as_str()
                });
            return Err(format!("no prototypes compiled to LLVM: {why}"));
        }
        if self.function.is_none() {
            self.module.export_table(EXPORTS)?;
        }
        self.module.optimize(self.opt)?;
        Ok(self.module)
    }
}

fn prepare<L: Lang>(
    lang: &L, p: &Proto<L>, calls: &KernelCalls, trace_entries: bool,
) -> Result<(Function, translate::Rest, String), String> {
    L::JIT.ok_or("no JIT spec")?;
    let regs = hint::entry_regs(p);
    let hints = aot::hints(lang, p, &regs);
    let kernels = (!calls.is_empty()).then_some(calls);
    let (func, rest) = translate::build_with_kernels(p, &hints, None, kernels, trace_entries)?;
    if rest.externs.len() != rest.syms.len() {
        return Err("unbound LLVM import".into());
    }
    let code: Vec<_> = rest
        .syms
        .iter()
        .filter_map(|s| match s {
            translate::Sym::Code(addr) => Some(*addr),
            _ => None,
        })
        .collect();
    if func
        .insts
        .iter()
        .any(|d| matches!(d, InstData::Iconst { imm, .. } if aot::near_code(*imm, &code)))
    {
        return Err("the code embeds an address of the binary".into());
    }
    let symbol = key(&func, p, calls);
    Ok((func, rest, symbol))
}

fn hash_body(f: &Function, h: &mut impl std::hash::Hasher) {
    for class in 0..=AliasClass::LAST {
        f.cell(AliasClass(class)).hash(h);
    }
    f.funcs.len().hash(h);
    for import in &f.funcs {
        (import.id, import.sig).hash(h);
    }
    f.layout.hash(h);
    for &block in &f.layout {
        let b = &f.blocks[block.index()];
        b.params.len().hash(h);
        for &v in &b.params {
            (v, f.value_type(v)).hash(h);
        }
        b.insts.len().hash(h);
        for &i in &b.insts {
            (f.inst(i), f.results(i), f.mem_flags(i), f.call_effects(i)).hash(h);
        }
    }
}

fn import_offsets<L: Lang>() -> (i32, i32) {
    (
        layout::layout::<L>().jf_chunk,
        (offset_of!(Proto<L>, jit) + offset_of!(ProtoJit, llvm_imports)) as i32,
    )
}

// Hash the complete typed instruction stream, including call signatures and
// the two layout offsets introduced below. Do this before optimization so a
// cache hit needs no optimizer or LLVM builder. An explicitly loaded body
// keeps its build-time optimizations even if the runtime requests a different
// level. Never hash process addresses or the runtime's import table.
fn key<L: Lang>(f: &Function, p: &Proto<L>, calls: &KernelCalls) -> String {
    struct Digest(Sha256);
    impl std::hash::Hasher for Digest {
        fn finish(&self) -> u64 {
            u64::from_le_bytes(self.0.clone().finalize()[..8].try_into().unwrap())
        }
        fn write(&mut self, bytes: &[u8]) {
            self.0.update(bytes);
        }
    }
    let mut h = Digest(Sha256::new());
    (
        "lumen-llvm-v1",
        std::any::type_name::<L>(),
        import_offsets::<L>(),
        &f.sig,
        &f.sigs,
    )
        .hash(&mut h);
    hash_body(f, &mut h);
    if !calls.locals.is_empty() {
        // A caller can keep identical bytecode when the implementation of a
        // separately compiled callee changes. Bind its entire transitive graph.
        "numeric-calls-v1".hash(&mut h);
        calls.locals.len().hash(&mut h);
        for local in &calls.locals {
            (local.frame, local.no_inline, &local.pointers, &local.values, &local.body.sig, &local.body.sigs).hash(&mut h);
            hash_body(&local.body, &mut h);
        }
    }
    let digest = h.0.finalize();
    let mut name = prefix(p.code.len(), p.nparams, &p.name);
    for byte in digest {
        use std::fmt::Write;
        write!(name, "{byte:02x}").unwrap();
    }
    name
}

// Keep useful names in IR and profilers, without encoding the path of a
// top-level script. This is only an index. The digest decides correctness.
fn prefix(words: usize, params: u8, name: &str) -> String {
    let mut s = format!("lumen_vm_{words}_{params}_");
    if name.contains(['/', '\\']) || name.starts_with('@') {
        s.push_str("entry");
    } else if name == "<anonymous>" || name == "anonymous" {
        // A bundled JS wrapper is anonymous. A Function-constructor wrapper
        // has the literal name "anonymous". Both still require an exact hash.
        s.push_str("anonymous");
    } else {
        s.extend(
            name.chars()
                .take(64)
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }),
        );
    }
    s.push('_');
    s
}

fn define<L: Lang>(
    module: &mut Module,
    mut f: Function,
    rest: &translate::Rest,
    name: &str,
    opt: Optimization,
    calls: KernelCalls,
    next_local: &mut u32,
) -> Result<(), String> {
    let default = match opt {
        Optimization::None => None,
        Optimization::Speed => Some(OptLevel::Speed),
        Optimization::Size => Some(OptLevel::Size),
    };
    if let Some(level) = default {
        // Reuse the verifier's CFG and leave target-specific vectorization
        // to LLVM. The process override controls only Lumen's SSA passes.
        optimize_verified(&mut f, OptLevel::configured_or(level), false)?;
    } else {
        lumen_codegen::verify::verify(&f)?;
    }
    if !rest.externs.is_empty() {
        // Keep the symbolic calls through Lumen optimization (including its
        // alias/effect analysis), then lower to the ordinary IR for a load
        // and indirect C call. No transformation is language-specific.
        let (chunk_offset, imports_offset) = import_offsets::<L>();
        let entry = f.entry();
        let frame = f.blocks[entry.index()].params[0];
        let chunk = f.make_inst(InstData::Load {
            kind: PTR_MEM,
            addr: frame,
            offset: chunk_offset,
        });
        let table = f.make_inst(InstData::Load {
            kind: PTR_MEM,
            addr: f.results(chunk)[0],
            offset: imports_offset,
        });
        let addr = f.results(table)[0];
        let slot = |id: u32| -> Result<InstData, String> {
            if id as usize >= rest.externs.len() {
                return Err("LLVM import out of range".into());
            }
            let offset = i32::try_from(u64::from(id) * 8).map_err(|_| "too many LLVM imports")?;
            Ok(InstData::Load {
                kind: MemKind::I64,
                addr,
                offset,
            })
        };
        for idx in 0..f.layout.len() {
            let block = f.layout[idx].index();
            let old = std::mem::take(&mut f.blocks[block].insts);
            let mut insts = Vec::with_capacity(old.len() + 2);
            if block == entry.index() {
                insts.extend([chunk, table]);
            }
            for i in old {
                match f.inst(i) {
                    InstData::SymbolAddr { id } => f.insts[i.index()] = slot(*id)?,
                    InstData::Call { func, args } => {
                        let ext = &f.funcs[func.index()];
                        if ext.id >= calls::FIRST && ext.id - calls::FIRST < calls.locals.len() as u32 {
                            insts.push(i);
                            continue;
                        }
                        let (sig, load, args) = (ext.sig, slot(ext.id)?, args.clone());
                        let target = f.make_inst(load);
                        insts.push(target);
                        f.insts[i.index()] = InstData::CallIndirect {
                            sig,
                            callee: f.results(target)[0],
                            args,
                        };
                    }
                    _ => {}
                }
                insts.push(i);
            }
            f.blocks[block].insts = insts;
        }
    }
    // IDs in the digest are relative to the caller. Assign module-wide
    // IDs only now, so compilation order cannot affect cache lookups.
    let count = calls.locals.len() as u32;
    if count != 0 {
        let relocate = |body: &mut Function| -> Result<(), String> {
            for ext in &mut body.funcs {
                if ext.id >= calls::FIRST && ext.id - calls::FIRST < count {
                    ext.id = ext.id.checked_add(*next_local).ok_or("too many LLVM functions")?;
                }
            }
            Ok(())
        };
        for (i, mut local) in calls.locals.into_iter().enumerate() {
            relocate(&mut local.body)?;
            let id = (calls::FIRST + i as u32).checked_add(*next_local).ok_or("too many LLVM functions")?;
            module.define_local(id, &local.body, &local.pointers, &local.values, local.frame, local.no_inline)?;
        }
        relocate(&mut f)?;
        *next_local += count;
    }
    module.define(name, &f)
}

#[derive(Clone)]
enum Mode {
    OnDemand,
    Cached(Rc<Code>, Rc<BTreeSet<String>>),
}

enum Code {
    Engine(Jit),
    Linked {
        entries: BTreeMap<String, usize>,
        // Keep the module mapped until the last installed function dies.
        _library: Option<lumen_os::dynlib::Library>,
    },
}

impl Code {
    fn address(&self, symbol: &str) -> Option<usize> {
        match self {
            Self::Engine(jit) => jit.address(symbol),
            Self::Linked { entries, .. } => entries.get(symbol).copied(),
        }
    }
}

thread_local! {
    static MODE: RefCell<Option<Mode>> = const { RefCell::new(None) };
}

/// Compile on first use on the current thread. Set the VM's tier to eager
/// separately to include cold functions.
pub fn enable() -> Result<(), String> {
    host_module()?;
    MODE.with(|m| *m.borrow_mut() = Some(Mode::OnDemand));
    Ok(())
}

/// Use matching functions from a trusted bitcode module on this thread.
/// Unmatched bodies retain normal tiering; installed code keeps its engine alive.
///
/// # Safety
/// Treat bitcode as native code. The module must come from this backend and
/// implement the Lumen frame ABI for each exported body.
pub unsafe fn load_bitcode(bytes: &[u8]) -> Result<(), String> {
    let module = Module::from_bitcode(bytes)?;
    let names = module.functions();
    let shapes = index(names.iter())?;
    let code = Code::Engine(module.jit()?);
    MODE.with(|m| *m.borrow_mut() = Some(Mode::Cached(Rc::new(code), Rc::new(shapes))));
    Ok(())
}

fn index<'a>(names: impl Iterator<Item = &'a String>) -> Result<BTreeSet<String>, String> {
    let shapes: BTreeSet<String> = names
        .filter_map(|s| {
            let (prefix, digest) = s.rsplit_once('_')?;
            if !prefix.starts_with("lumen_vm_")
                || digest.len() != 64
                || !digest.bytes().all(|c| c.is_ascii_hexdigit())
            {
                return None;
            }
            Some(format!("{prefix}_"))
        })
        .collect();
    if shapes.is_empty() {
        return Err("no Lumen VM functions in LLVM module".into());
    }
    Ok(shapes)
}

const EXPORTS: &str = "lumen_llvm_exports_v1";

/// One element of the null-terminated array exported by a linked LLVM object.
#[repr(C)]
pub struct NativeEntry {
    pub name: *const c_char,
    pub address: *const (),
}

/// Bind a statically linked object. Requires neither LLVM nor a dynamic linker.
///
/// # Safety
/// `exports` must point at the complete, null-terminated `lumen_llvm_exports_v1`
/// array emitted by this backend and linked into the application for its lifetime.
pub unsafe fn load_native(exports: *const NativeEntry) -> Result<(), String> {
    // SAFETY: the caller guarantees the table and code are permanently live.
    unsafe { bind(exports, None) }
}

/// Bind a trusted shared library produced by linking this backend's object.
/// Only an explicit file is loaded. Resolves no LLVM API symbols.
///
/// # Safety
/// The library must contain trusted native code and the export table generated
/// by this backend, with its Lumen frame ABI intact.
pub unsafe fn load_library(path: &std::path::Path) -> Result<(), String> {
    let file = path
        .canonicalize()
        .map_err(|why| format!("{}: {why}", path.display()))?;
    let lib = lumen_os::dynlib::Library::open(file.to_str().ok_or("invalid library path")?)?;
    let exports = lib
        .raw()
        .symbol(EXPORTS)
        .ok_or("missing Lumen LLVM export table")?;
    // SAFETY: the caller guarantees the export ABI; bind keeps lib alive.
    unsafe { bind(exports.cast(), Some(lib)) }
}

unsafe fn bind(
    mut exports: *const NativeEntry,
    library: Option<lumen_os::dynlib::Library>,
) -> Result<(), String> {
    if exports.is_null() {
        return Err("null LLVM export table".into());
    }
    let mut entries = BTreeMap::new();
    loop {
        // SAFETY: the object owns the array, each C string and every entry.
        let row = unsafe { &*exports };
        if row.name.is_null() && row.address.is_null() {
            break;
        }
        if row.name.is_null() || row.address.is_null() {
            return Err("invalid LLVM export table".into());
        }
        let name = unsafe { CStr::from_ptr(row.name) }
            .to_str()
            .map_err(|_| "invalid LLVM symbol")?;
        if entries
            .insert(name.to_owned(), row.address as usize)
            .is_some()
        {
            return Err("duplicate LLVM export".into());
        }
        exports = unsafe { exports.add(1) };
    }
    let shapes = index(entries.keys())?;
    let code = Code::Linked {
        entries,
        _library: library,
    };
    MODE.with(|m| *m.borrow_mut() = Some(Mode::Cached(Rc::new(code), Rc::new(shapes))));
    Ok(())
}

/// Request one early lookup only for shapes present in a loaded module.
/// A full typed SSA key is still required to actually install anything.
pub(in crate::bytecode) fn initial_tier(
    words: usize,
    params: u8,
    name: &str,
) -> crate::exec::tier::TierCounters {
    let tier = crate::exec::tier::TierCounters::default();
    MODE.with(|mode| {
        if matches!(&*mode.borrow(), Some(Mode::Cached(_, shapes)) if shapes.contains(&prefix(words, params, name))) {
            tier.fstate.set(crate::exec::tier::FS_PENDING);
        }
    });
    tier
}

/// Whether this thread requested LLVM for new code.
pub fn enabled() -> bool {
    MODE.with(|m| m.borrow().is_some())
}

/// Whether executing code should trigger LLVM compilation on this thread.
pub fn on_demand() -> bool {
    MODE.with(|m| matches!(*m.borrow(), Some(Mode::OnDemand)))
}

/// A prelinked table can be used even by hosts that forbid runtime compilation.
pub(super) fn linked() -> bool {
    MODE.with(|m| {
        matches!(&*m.borrow(), Some(Mode::Cached(code, _)) if matches!(**code, Code::Linked { .. }))
    })
}

pub fn disable() {
    MODE.with(|m| *m.borrow_mut() = None);
}

pub(super) fn try_install<L: Lang>(lang: &mut L, p: &Proto<L>) -> bool {
    if p.jit.llvm_missed.get() {
        return false;
    }
    let Some(mode) = MODE.with(|m| m.borrow().clone()) else {
        return false;
    };
    if let Mode::Cached(_, shapes) = &mode {
        if !shapes.contains(&prefix(p.code.len(), p.nparams, &p.name)) {
            stats::count(|s| s.unmatched += 1);
            return false;
        }
    }
    let result = install(lang, p, mode);
    p.jit.llvm_missed.set(result.is_err());
    if result.is_err() {
        stats::count(|s| s.unavailable += 1);
    }
    if super::log_enabled() {
        match &result {
            Ok(()) => super::log(format_args!("{}: installed LLVM code", p.name)),
            Err(e) => super::log(format_args!("{}: LLVM fallback: {e}", p.name)),
        }
    }
    result.is_ok()
}

fn install<L: Lang>(lang: &mut L, p: &Proto<L>, mode: Mode) -> Result<(), String> {
    let calls = lang.llvm_calls(p);
    let sites = calls.len();
    // Only instrument on-demand code in an explicit diagnostic session.
    // Saved modules and their lookup keys must be independent of logging.
    let trace_entries = matches!(mode, Mode::OnDemand) && super::log_enabled() && stats().is_some();
    let (func, mut rest, symbol) = prepare(lang, p, &calls, trace_entries)?;
    let jit = match mode {
        Mode::Cached(jit, _) => jit,
        Mode::OnDemand => {
            let mut m = host_module()?;
            define::<L>(&mut m, func, &rest, &symbol, Optimization::Speed, calls, &mut 0)?;
            m.optimize(Optimization::Speed)?;
            Rc::new(Code::Engine(m.jit()?))
        }
    };
    let entry = jit
        .address(&symbol)
        .ok_or("no matching body in LLVM module")?;
    if sites > 0 && super::log_enabled() {
        super::log(format_args!("{}: {sites} guarded numeric LLVM call site(s)", p.name));
    }
    let imports = std::mem::take(&mut rest.externs).into_boxed_slice();
    p.jit.llvm_imports.set(imports.as_ptr() as usize);
    p.jit.compiles.set(1);
    super::place_translated(p, rest, entry, Box::new((jit, imports)), true);
    stats::count(|s| {
        s.installed += 1;
        s.numeric_sites += sites as u64;
    });
    Ok(())
}
