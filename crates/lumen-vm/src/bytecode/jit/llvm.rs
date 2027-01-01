//! Lowering of Lumen IR to LLVM: the only way into LLVM. The JIT never uses it.

use lumen_llvm::{Module, Optimization, TargetSpec};

#[cfg(feature = "aot-dynamic-lowering")]
mod dynamic;
#[cfg(all(test, feature = "aot-dynamic-lowering"))]
pub(crate) use dynamic::is_twin;

#[cfg(feature = "aot-runtime-manifest")]
mod manifest;
#[cfg(feature = "aot-runtime-manifest")]
pub use manifest::{RuntimeManifest, RuntimeRequirements};

/// Compiles one Lumen IR program into a native module.
pub struct Compiler {
    module: Module,
    #[cfg(feature = "llvm-stream-macho")]
    stream: Option<lumen_llvm::BodyStream>,
    /// Numeric C wrappers requested for a dynamic program, with their arity.
    #[cfg(feature = "aot-dynamic-lowering")]
    dynamic_exports: Vec<(String, usize)>,
    #[cfg(feature = "aot-dynamic-lowering")]
    standalone_host: bool,
    #[cfg(feature = "aot-dynamic-lowering")]
    output_only: bool,
    #[cfg(feature = "aot-dynamic-lowering")]
    /// The optional runtime features the lowered dynamic program calls into.
    runtime_features: std::collections::BTreeSet<&'static str>,
    #[cfg(feature = "aot-runtime-manifest")]
    runtime_intrinsics: std::collections::BTreeSet<u32>,
    #[cfg(feature = "aot-runtime-manifest")]
    runtime_image: u32,
    /// The native modules the embedder registers, with their signatures when they were given: an
    /// import of one of these names that no source satisfies loads it at run time.
    natives: std::collections::BTreeMap<String, Option<String>>,
    opt: Optimization,
    /// How many threads compile a large program, see [`Module::compile`].
    threads: Option<usize>,
    function: Option<String>,
    pub compiled: usize,
}

impl Compiler {
    /// Compile a standalone program with a plain C ABI. No VM layout is
    /// embedded. Without a target the bitcode is portable.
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

    /// Build for the machine this runs on, at the level [`TargetSpec::host`] names, before any
    /// function is optimized.
    pub fn target_host(&mut self) -> Result<(), String> {
        let triple = self.module.host_triple();
        self.module.set_target_spec(TargetSpec::host(&triple))?;
        #[cfg(feature = "llvm-loop-simd")]
        if self.opt != Optimization::None {
            self.module.enable_loop_simd();
        }
        Ok(())
    }

    /// Keep large hosted callbacks in bounded groups until native linking.
    #[cfg(feature = "llvm-stream-macho")]
    pub fn stream_bodies(&mut self) { self.stream.get_or_insert_with(|| lumen_llvm::BodyStream::for_objects(self.opt, self.threads)); }

    /// Compile a large program on this many threads. The result does not depend on it.
    pub fn set_threads(&mut self, threads: usize) { self.threads = Some(threads); }

    /// Version of the LLVM library in use.
    pub fn llvm_version(&self) -> (u32, u32, u32) { self.module.llvm_version() }

    /// Select a freestanding ELF module.
    pub fn set_console_abi(&mut self) -> Result<(), String> {
        if !self.standalone() || self.compiled != 0 {
            return Err("select the console ABI before adding standalone exports".into());
        }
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

    /// Declare that the embedder registers the native module `name`.
    pub fn add_native(&mut self, name: &str) { self.natives.entry(name.to_owned()).or_default(); }

    /// Declare that the embedder registers the native module `name`, whose signatures `text`
    /// holds (`lumen_bind::signature`). Languages that resolve names or check calls before the
    /// program runs read them.
    pub fn add_native_signatures(&mut self, name: &str, text: String) { self.natives.insert(name.to_owned(), Some(text)); }

    /// Whether the embedder registers the native module `name`.
    pub fn native(&self, name: &str) -> bool { self.natives.contains_key(name) }

    /// The native modules the embedder registers.
    pub fn natives(&self) -> impl Iterator<Item = &str> { self.natives.keys().map(String::as_str) }

    /// The native modules declared with signatures, with the text of their signatures.
    pub fn native_signatures(&self) -> impl Iterator<Item = (&str, &str)> {
        self.natives.iter().filter_map(|(name, text)| Some((name.as_str(), text.as_deref()?)))
    }

    /// What functions of the native module `name` do, where its signatures say that, by the names that `host` gives them.
    #[cfg(feature = "aot-dynamic-lowering")]
    pub(crate) fn native_bodies(&self, name: &str, host: &str) -> Result<Vec<(String, lumen_common::native::body::Body)>, String> {
        let Some(Some(text)) = self.natives.get(name) else { return Ok(vec![]) };
        let module = lumen_bind::signature::Module::parse_named(name, text, host)?;
        Ok(module.functions.iter().filter(|f| f.exposed_to(host)).filter_map(|f| Some((f.member(host).to_owned(), f.body.clone()?))).collect())
    }

    pub fn standalone(&self) -> bool {
        self.function.is_some()
    }

    fn with_module(opt: Optimization, module: Module, function: Option<String>) -> Self {
        Self {
            module,
            #[cfg(feature = "llvm-stream-macho")]
            stream: None,
            opt,
            threads: None,
            function,
            #[cfg(feature = "aot-dynamic-lowering")]
            dynamic_exports: vec![],
            #[cfg(feature = "aot-dynamic-lowering")]
            standalone_host: false,
            #[cfg(feature = "aot-dynamic-lowering")]
            output_only: false,
            #[cfg(feature = "aot-dynamic-lowering")]
            runtime_features: Default::default(),
            #[cfg(feature = "aot-runtime-manifest")]
            runtime_intrinsics: Default::default(),
            #[cfg(feature = "aot-runtime-manifest")]
            runtime_image: 0,
            natives: Default::default(),
            compiled: 0,
        }
    }

    /// The optimized module.
    pub fn finish(self) -> Result<Module, String> {
        let (opt, threads) = (self.opt, self.threads);
        self.lowered()?.optimize_parts(opt, threads)
    }

    /// One relocatable object with the whole program.
    pub fn finish_object(self) -> Result<Vec<u8>, String> {
        let (module, opt, threads) = self.object_input()?;
        module.compile(opt, threads)
    }

    /// Allow a host linker to combine relocatable parts of a large Mach-O object.
    #[cfg(feature = "llvm-parallel-macho")]
    pub fn finish_object_with_linker(self, link: impl FnOnce(&[Vec<u8>]) -> Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
        #[cfg(feature = "llvm-stream-macho")]
        let (stream, this) = { let mut this = self; (this.stream.take(), this) };
        #[cfg(not(feature = "llvm-stream-macho"))]
        let this = self;
        let (module, opt, threads) = this.object_input()?;
        #[cfg(feature = "llvm-stream-macho")]
        if let Some(stream) = stream { return stream.compile(module, opt, threads, link); }
        module.compile_with_linker(opt, threads, link)
    }

    fn object_input(self) -> Result<(Module, Optimization, Option<usize>), String> {
        let (opt, threads) = (self.opt, self.threads);
        let mut module = self.lowered()?;
        // An object that is done shares its state with no other one, so it can be divided.
        module.seal_state();
        Ok((module, opt, threads))
    }

    fn lowered(self) -> Result<Module, String> {
        if self.compiled == 0 {
            return Err("no functions compiled to LLVM".into());
        }
        let module = self.module;
        #[cfg(feature = "llvm-stream-macho")]
        if let Some(stream) = self.stream {
            let mut module = module;
            stream.join(&mut module)?;
            return Ok(module);
        }
        Ok(module)
    }
}
