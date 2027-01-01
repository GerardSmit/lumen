//! Optional LLVM target machines for optimization and object emission.
use super::{api::*, Module, Optimization};
use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::Once;

/// Target selection for a module. Empty CPU and feature strings let LLVM
/// choose the defaults for the triple.
#[derive(Clone, Copy, Debug)]
pub struct TargetSpec<'a> {
    pub triple: &'a str,
    pub cpu: &'a str,
    /// Comma-separated LLVM subtarget features, for example `+vfp2,-neon`.
    pub features: &'a str,
}

impl<'a> From<&'a str> for TargetSpec<'a> {
    fn from(triple: &'a str) -> Self {
        Self {
            triple,
            cpu: "",
            features: "",
        }
    }
}

impl<'a> TargetSpec<'a> {
    /// The host `triple` at the level a build for it assumes: on x86-64 that is x86-64-v2 (SSE4.2,
    /// POPCNT), which every machine that runs Windows 11 has, so rounding is an instruction and not
    /// a call. Other architectures keep LLVM's defaults.
    pub fn host(triple: &'a str) -> Self {
        Self { triple, cpu: if triple.starts_with("x86_64") { "x86-64-v2" } else { "" }, features: "" }
    }
}

#[derive(PartialEq)]
pub(super) struct Tuning {
    pub(super) cpu: CString,
    pub(super) features: CString,
}

impl Tuning {
    fn new(spec: TargetSpec<'_>) -> Result<Self, String> {
        if !spec.features.is_empty()
            && spec.features.split(',').any(|f| {
                f.len() < 2 || !f.starts_with(['+', '-']) || f.contains(char::is_whitespace)
            })
        {
            return Err("expected LLVM features like +vfp2,-neon".into());
        }
        let mut features = spec.features.to_owned();
        if aligned_only(spec.triple) && !features.contains("strict-align") {
            if !features.is_empty() { features.push(','); }
            features.push_str("+strict-align");
        }
        Ok(Self {
            cpu: CString::new(spec.cpu).map_err(|_| "NUL in LLVM CPU")?,
            features: CString::new(features).map_err(|_| "NUL in LLVM features")?,
        })
    }

    // Machine options alone disappear when the module is serialized. Carry
    // them on each definition for downstream bitcode consumers as well.
    pub(super) unsafe fn apply(&self, api: &Api, function: Val) {
        for (attr, value) in [
            (c"target-cpu", &self.cpu),
            (c"target-features", &self.features),
        ] {
            if !value.as_bytes().is_empty() {
                (api.LLVMAddTargetDependentFunctionAttr)(function, attr.as_ptr(), value.as_ptr());
            }
        }
    }
}

pub(super) fn initialize(api: &Api) {
    // All target registrations mutate LLVM's global registry. Finish them
    // before any thread looks up a target. Distributions ship different sets.
    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        // SAFETY: all initialization functions in llvm-c/Target.h take no
        // arguments and return void. The library lives for the process.
        (api.LLVMLinkInMCJIT)();
        for arch in [
            "X86",
            "AArch64",
            "ARM",
            "Mips",
            "M68k",
            "PowerPC",
            "RISCV",
            "WebAssembly",
            "SystemZ",
            "LoongArch",
            "Sparc",
        ] {
            let init = |component: &str| {
                api.lib
                    .function::<unsafe extern "C" fn()>(&format!("LLVMInitialize{arch}{component}"))
            };
            if let (Ok(info), Ok(target), Ok(mc), Ok(printer)) = (
                init("TargetInfo"),
                init("Target"),
                init("TargetMC"),
                init("AsmPrinter"),
            ) {
                info();
                target();
                mc();
                printer();
            }
        }
    });
}

/// Use the same architecture names for target policy, retaining LLVM's full triple for code generation.
pub(super) fn architecture(triple: &str) -> &str {
    match triple.split('-').next().unwrap_or_default() {
        "arm64" | "arm64e" => "aarch64",
        // The same instructions, but 32-bit pointers. Keep it out of 64-bit object merging.
        "arm64_32" => "aarch64_32",
        arch => arch,
    }
}

/// Whether a processor with this architecture may read or write only at multiples of the size. LLVM knows that of the
/// others, but for ARM it relies on its caller to say so.
fn aligned_only(triple: &str) -> bool {
    let arch = architecture(triple);
    let Some(version) = arch.strip_prefix("arm").or_else(|| arch.strip_prefix("thumb")) else { return false };
    let version = version.strip_prefix("eb").unwrap_or(version);
    version.is_empty() || ["v4", "v5", "v6m", "v6-m", "v8m.base"].iter().any(|old| version.starts_with(old))
}

fn supports_vectors(triple: &str, features: &str) -> bool {
    let has = |feature| features.split(',').any(|f| f == feature);
    match architecture(triple) {
        "x86_64" => !has("-sse") && !has("-sse2") && !has("+soft-float"),
        "aarch64" | "aarch64_be" | "aarch64_32" => !has("-neon") && !has("-fp-armv8"),
        "wasm32" | "wasm64" => has("+simd128") && !has("-simd128"),
        a if a.starts_with("arm") || a.starts_with("thumb") => {
            has("+neon") && !has("-neon") && !has("+soft-float")
        }
        _ => false,
    }
}

impl Module {
    /// Only choose register vectors for a known SIMD target. In particular
    /// ARM VFP alone does not provide NEON. Portable modules stay scalar
    /// until a later target-aware optimizer chooses a vector width.
    pub(super) fn register_vectors(&self) -> bool {
        let Some(triple) = self.target() else { return false };
        let features = self.tuning.as_ref().and_then(|t| t.features.to_str().ok()).unwrap_or_default();
        supports_vectors(&triple, features)
    }

    /// Whether the target has the low half of an integer first in memory, as a module without a target has.
    pub fn little_endian(&self) -> bool {
        // SAFETY: the module owns its layout. LLVMBigEndian = 0, LLVMLittleEndian = 1.
        unsafe { (self.api.LLVMByteOrder)((self.api.LLVMGetModuleDataLayout)(self.raw)) != 0 }
    }

    /// The architecture, OS and ABI LLVM was built to run on.
    pub fn host_triple(&self) -> String {
        // SAFETY: LLVM returns an owned message.
        unsafe { message(self.api, (self.api.LLVMGetDefaultTargetTriple)()) }
    }

    /// The module's target triple, if it has been specialized for a target.
    pub fn target(&self) -> Option<String> {
        // SAFETY: the module owns the NUL-terminated triple.
        let s = unsafe { CStr::from_ptr((self.api.LLVMGetTarget)(self.raw)) };
        (!s.is_empty()).then(|| s.to_string_lossy().into_owned())
    }

    /// The bytes of an address on the selected target.
    pub fn address_bytes(&self) -> Option<u32> {
        if self.machine == Machine::NULL { return None; }
        // SAFETY: the machine is alive, and the layout made from it is given back.
        unsafe {
            let layout = (self.api.LLVMCreateTargetDataLayout)(self.machine);
            let bytes = (self.api.LLVMPointerSize)(layout);
            (self.api.LLVMDisposeTargetData)(layout);
            Some(bytes)
        }
    }

    /// Select a target *before* optimization. The front end is responsible for
    /// any ABI-dependent constants or memory layouts already present in its IR.
    /// A module with a target cannot be silently retargeted.
    pub fn set_target(&mut self, triple: &str) -> Result<(), String> {
        self.set_target_spec(triple.into())
    }

    unsafe fn create_machine(&self, triple: &CStr, tuning: &Tuning) -> Result<Machine, String> {
        let api = self.api;
        let mut target = Target::NULL;
        let mut err = ptr::null_mut();
        if (api.LLVMGetTargetFromTriple)(triple.as_ptr(), &mut target, &mut err) != 0 {
            return Err(message(api, err));
        }
        // LLVMCodeGenLevelNone = 0, LLVMCodeGenLevelAggressive = 3.
        let level = if self.level == Optimization::None { 0 } else { 3 };
        // Desktop linkers make position-independent executables, and shared libraries need it too.
        // Bare-metal targets retain their default relocation model.
        let name = triple.to_string_lossy();
        let desktop = ["windows", "linux", "darwin", "macos"].iter().any(|os| name.contains(os));
        let reloc = if desktop || triple.to_bytes() == self.host_triple().as_bytes() { 2 } else { 0 };
        let (cpu, features) = (tuning.cpu.as_ptr(), tuning.features.as_ptr());
        let machine = (api.LLVMCreateTargetMachine)(target, triple.as_ptr(), cpu, features, level, reloc, 0);
        if machine == Machine::NULL { return Err("cannot create LLVM target machine".into()); }
        Ok(machine)
    }

    /// Choose how much work code generation does, also for a target that is already selected.
    pub(super) fn set_level(&mut self, level: Optimization) -> Result<(), String> {
        let same = (self.level == Optimization::None) == (level == Optimization::None);
        self.level = level;
        if same || self.machine == Machine::NULL { return Ok(()); }
        let (Some(triple), Some(tuning)) = (self.target(), &self.tuning) else { return Ok(()) };
        let triple = CString::new(triple).map_err(|_| "NUL in target triple")?;
        // SAFETY: the new machine has the target and layout of the one it replaces, which nothing else refers to.
        unsafe {
            let machine = self.create_machine(&triple, tuning)?;
            (self.api.LLVMDisposeTargetMachine)(std::mem::replace(&mut self.machine, machine));
        }
        Ok(())
    }

    /// As `set_target`, with explicit LLVM CPU and instruction set features.
    pub fn set_target_spec(&mut self, spec: TargetSpec<'_>) -> Result<(), String> {
        let tuning = Tuning::new(spec)?;
        let api = self.api;
        initialize(api);
        let triple = CString::new(spec.triple).map_err(|_| "NUL in target triple")?;
        // SAFETY: LLVM copies the triple, returns a borrowed target and
        // transfers ownership of the machine to this module.
        unsafe {
            let name = message(api, (api.LLVMNormalizeTargetTriple)(triple.as_ptr()));
            if let Some(old) = self.target() {
                if old != name {
                    return Err(format!("LLVM module already targets {old}"));
                }
                if self.machine != Machine::NULL {
                    if self.tuning.as_ref() != Some(&tuning) {
                        return Err("LLVM target CPU and features already set".into());
                    }
                    return Ok(());
                }
            }
            let triple = CString::new(name).unwrap();
            let machine = self.create_machine(&triple, &tuning)?;
            (api.LLVMSetTarget)(self.raw, triple.as_ptr());
            self.machine = machine;
            let layout = (api.LLVMCreateTargetDataLayout)(machine);
            (api.LLVMSetModuleDataLayout)(self.raw, layout);
            (api.LLVMDisposeTargetData)(layout);
            let mut f = (api.LLVMGetFirstFunction)(self.raw);
            while f != Val::NULL {
                if (api.LLVMIsDeclaration)(f) == 0 {
                    tuning.apply(api, f);
                }
                f = (api.LLVMGetNextFunction)(f);
            }
            self.tuning = Some(tuning);
        }
        Ok(())
    }

    /// Emit a relocatable object for the selected target, defaulting to the
    /// host. Code generation can mutate the module, so this consumes it.
    pub fn object(self) -> Result<Vec<u8>, String> {
        self.verify()?;
        self.object_verified()
    }

    /// Emit directly after a successful optimization or link verification.
    pub(super) fn object_verified(mut self) -> Result<Vec<u8>, String> {
        if self.machine == Machine::NULL {
            self.set_target(&self.target().unwrap_or_else(|| self.host_triple()))?;
        }
        let mut buf = Buffer::NULL;
        let mut err = ptr::null_mut();
        // SAFETY: the verified module has the same layout as the live machine.
        // LLVMObjectFile = 1. Success transfers ownership of the output buffer.
        unsafe {
            if (self.api.LLVMTargetMachineEmitToMemoryBuffer)(
                self.machine,
                self.raw,
                1,
                &mut err,
                &mut buf,
            ) != 0
            {
                return Err(message(self.api, err));
            }
            let object = super::Output { api: self.api, raw: buf };
            drop(self);
            Ok(object.bytes().to_vec())
        }
    }
}

#[test]
fn old_arm_processors_access_only_aligned_memory() {
    for (triple, given, features) in [
        ("thumbv5te-unknown-none-eabi", "+soft-float", "+soft-float,+strict-align"),
        ("armv4t-none-eabi", "", "+strict-align"),
        ("armebv5-none-eabi", "", "+strict-align"),
        ("thumbv6m-none-eabi", "", "+strict-align"),
        ("armv5te-none-eabi", "-strict-align", "-strict-align"),
        ("armv6k-nintendo-3ds", "+vfp2", "+vfp2"),
        ("thumbv7em-none-eabihf", "", ""),
        ("arm64-apple-darwin", "", ""),
        ("mipsel-sony-psx", "+soft-float", "+soft-float"),
    ] {
        let Ok(tuning) = Tuning::new(TargetSpec { triple, cpu: "", features: given }) else { panic!("{triple}") };
        assert_eq!(tuning.features.to_str(), Ok(features), "{triple}");
    }
}

#[test]
fn target_triples_select_vectors_and_object_merging() {
    for (triple, features, vectors, merge) in [
        ("arm64-apple-darwin24.6.0", "", true, false),
        ("arm64e-apple-ios", "", true, false),
        ("aarch64-apple-macosx", "", true, false),
        ("arm64_32-apple-watchos", "", true, false),
        ("arm64_32-unknown-linux-gnu", "", true, false),
        ("aarch64_32-unknown-linux-gnu", "", true, false),
        ("aarch64-unknown-linux-gnu", "", true, true),
        ("arm64-unknown-linux-gnu", "-neon", false, true),
        ("arm64e-apple-ios", "-fp-armv8", false, false),
        ("aarch64_be-unknown-linux-gnu", "", true, false),
        ("armv7-unknown-linux-gnueabihf", "+vfp2", false, false),
        ("armv7-unknown-linux-gnueabihf", "+neon", true, false),
        ("x86_64-pc-windows-msvc", "", true, true),
    ] {
        assert_eq!(supports_vectors(triple, features), vectors, "{triple} {features}");
        assert_eq!(super::merge::supports(triple), merge, "{triple}");
    }
}
