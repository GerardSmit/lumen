//! The subset of llvm-c we use. Load it like the other optional system libraries so
//! building Lumen and using any other backend never needs LLVM headers, a linker
//! dependency, or a particular llvm-config. Keep the handle alive with its symbols.

use lumen_os::dynlib::Library;
use std::ffi::{c_char, c_int, c_uint, CStr};
use std::sync::OnceLock;

// Distinct types matter: the C API uses many different opaque pointers.
macro_rules! handles {
    ($($name:ident),*) => {$(
        #[derive(Clone, Copy, PartialEq, Eq)]
        #[repr(transparent)]
        pub(super) struct $name(pub *mut std::ffi::c_void);
    )*};
}
handles!(
    Context, Mod, Builder, Ty, Val, Bb, Buffer, Engine, Options, Error, Machine, Target, Layout, Attr,
    Metadata, DebugBuilder, Use
);
macro_rules! nullable {
    ($($name:ident),*) => {$(impl $name {
        pub const NULL: Self = Self(std::ptr::null_mut());
    })*};
}
nullable!(Mod, Val, Bb, Engine, Error, Machine, Buffer, Target, Metadata, Attr, Use);
type Str = *const c_char;
type Message = *mut c_char;
type Int = c_int;
type UInt = c_uint;

macro_rules! api {
    ($($name:ident($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        #[allow(non_snake_case)]
        pub(super) struct Api {
            pub lib: Library,
            $(pub $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Api {
            fn open(path: &str) -> Result<Self, String> {
                let lib = Library::open(path)?;
                // SAFETY: signatures below match llvm-c/{Core,Analysis,BitReader,BitWriter,
                // Error,ExecutionEngine,Transforms/PassBuilder}.h. No symbol outlives lib.
                unsafe {
                    Ok(Self {
                        $($name: lib.function(stringify!($name))?,)*
                        lib,
                    })
                }
            }
        }
    };
}

api! {
    LLVMContextCreate() -> Context;
    LLVMContextDispose(Context);
    LLVMModuleCreateWithNameInContext(Str, Context) -> Mod;
    LLVMDisposeModule(Mod);
    LLVMCreateBuilderInContext(Context) -> Builder;
    LLVMAddModuleFlag(Mod, UInt, Str, usize, Metadata);
    LLVMValueAsMetadata(Val) -> Metadata;
    LLVMMetadataAsValue(Context, Metadata) -> Val;
    LLVMMDStringInContext2(Context, Str, usize) -> Metadata;
    LLVMMDNodeInContext2(Context, *mut Metadata, usize) -> Metadata;
    LLVMGetMDKindIDInContext(Context, Str, UInt) -> UInt;
    LLVMSetMetadata(Val, UInt, Val);
    LLVMDebugMetadataVersion() -> UInt;
    LLVMCreateDIBuilder(Mod) -> DebugBuilder;
    LLVMDisposeDIBuilder(DebugBuilder);
    LLVMDIBuilderFinalize(DebugBuilder);
    LLVMDIBuilderCreateFile(DebugBuilder, Str, usize, Str, usize) -> Metadata;
    LLVMDIBuilderCreateCompileUnit(DebugBuilder, UInt, Metadata, Str, usize, Int,
        Str, usize, UInt, Str, usize, UInt, UInt, Int, Int, Str, usize, Str, usize) -> Metadata;
    LLVMDIBuilderCreateSubroutineType(DebugBuilder, Metadata, *mut Metadata, UInt, UInt) -> Metadata;
    LLVMDIBuilderCreateFunction(DebugBuilder, Metadata, Str, usize, Str, usize, Metadata,
        UInt, Metadata, Int, Int, UInt, UInt, Int) -> Metadata;
    LLVMSetSubprogram(Val, Metadata);
    LLVMDIBuilderCreateDebugLocation(Context, UInt, UInt, Metadata, Metadata) -> Metadata;
    LLVMSetCurrentDebugLocation2(Builder, Metadata);
    LLVMDisposeBuilder(Builder);
    LLVMPositionBuilderAtEnd(Builder, Bb);
    LLVMGetInsertBlock(Builder) -> Bb;
    LLVMBlockAddress(Val, Bb) -> Val;
    LLVMAppendBasicBlockInContext(Context, Val, Str) -> Bb;
    LLVMFunctionType(Ty, *mut Ty, UInt, Int) -> Ty;
    LLVMStructTypeInContext(Context, *mut Ty, UInt, Int) -> Ty;
    LLVMPointerTypeInContext(Context, UInt) -> Ty;
    LLVMIntTypeInContext(Context, UInt) -> Ty;
    LLVMVoidTypeInContext(Context) -> Ty;
    LLVMFloatTypeInContext(Context) -> Ty;
    LLVMDoubleTypeInContext(Context) -> Ty;
    LLVMVectorType(Ty, UInt) -> Ty;
    LLVMTypeOf(Val) -> Ty;
    LLVMGlobalGetValueType(Val) -> Ty;
    LLVMAddFunction(Mod, Str, Ty) -> Val;
    LLVMSetSection(Val, Str);
    LLVMAddTargetDependentFunctionAttr(Val, Str, Str);
    LLVMDeleteFunction(Val);
    LLVMGetNamedFunction(Mod, Str) -> Val;
    LLVMGetFirstFunction(Mod) -> Val;
    LLVMGetNextFunction(Val) -> Val;
    LLVMGetValueName2(Val, *mut usize) -> Str;
    LLVMSetValueName2(Val, Str, usize);
    LLVMLinkModules2(Mod, Mod) -> Int;
    LLVMIsDeclaration(Val) -> Int;
    LLVMGetParam(Val, UInt) -> Val;
    LLVMGetNamedGlobal(Mod, Str) -> Val;
    LLVMGetFirstGlobal(Mod) -> Val;
    LLVMGetNextGlobal(Val) -> Val;
    LLVMAddGlobal(Mod, Ty, Str) -> Val;
    LLVMSetGlobalConstant(Val, Int);
    LLVMSetInitializer(Val, Val);
    LLVMSetLinkage(Val, UInt);
    LLVMSetFunctionCallConv(Val, UInt);
    LLVMSetInstructionCallConv(Val, UInt);
    LLVMGetLinkage(Val) -> UInt;
    LLVMSetVisibility(Val, UInt);
    LLVMGetFunctionCallConv(Val) -> UInt;
    LLVMCountParams(Val) -> UInt;
    LLVMIsGlobalConstant(Val) -> Int;
    LLVMGetFirstGlobalAlias(Mod) -> Val;
    LLVMGetFirstGlobalIFunc(Mod) -> Val;
    LLVMReplaceAllUsesWith(Val, Val);
    LLVMGetFirstUse(Val) -> Use;
    LLVMGetNextUse(Use) -> Use;
    LLVMGetUser(Use) -> Val;
    LLVMGetOperandUse(Val, UInt) -> Use;
    LLVMGetNumOperands(Val) -> Int;
    LLVMIsAInstruction(Val) -> Val;
    LLVMIsACallInst(Val) -> Val;
    LLVMIsAGlobalValue(Val) -> Val;
    LLVMGetInstructionParent(Val) -> Bb;
    LLVMGetBasicBlockParent(Bb) -> Val;
    LLVMGetFirstBasicBlock(Val) -> Bb;
    LLVMGetNextBasicBlock(Bb) -> Bb;
    LLVMGetFirstInstruction(Bb) -> Val;
    LLVMGetNextInstruction(Val) -> Val;
    LLVMGetEnumAttributeKindForName(Str, usize) -> UInt;
    LLVMCreateEnumAttribute(Context, UInt, u64) -> Attr;
    LLVMAddAttributeAtIndex(Val, UInt, Attr);
    LLVMRemoveEnumAttributeAtIndex(Val, UInt, UInt);
    LLVMGetEnumAttributeAtIndex(Val, UInt, UInt) -> Attr;
    LLVMGetAttributeCountAtIndex(Val, UInt) -> UInt;
    LLVMGetAttributesAtIndex(Val, UInt, *mut Attr);
    LLVMCountBasicBlocks(Val) -> UInt;
    LLVMBuildArrayAlloca(Builder, Ty, Val, Str) -> Val;
    LLVMBuildGEP2(Builder, Ty, Val, *mut Val, UInt, Str) -> Val;
    LLVMSetDLLStorageClass(Val, UInt);
    LLVMConstStringInContext(Context, Str, UInt, Int) -> Val;
    LLVMConstStructInContext(Context, *mut Val, UInt, Int) -> Val;
    LLVMConstArray2(Ty, *mut Val, u64) -> Val;
    LLVMConstInt(Ty, u64, Int) -> Val;
    LLVMConstNull(Ty) -> Val;
    LLVMConstAllOnes(Ty) -> Val;
    LLVMConstBitCast(Val, Ty) -> Val;
    LLVMConstVector(*mut Val, UInt) -> Val;
    LLVMGetUndef(Ty) -> Val;
    LLVMLookupIntrinsicID(Str, usize) -> UInt;
    LLVMGetIntrinsicDeclaration(Mod, UInt, *mut Ty, usize) -> Val;
    LLVMBuildPhi(Builder, Ty, Str) -> Val;
    LLVMAddIncoming(Val, *mut Val, *mut Bb, UInt);
    LLVMBuildRetVoid(Builder) -> Val;
    LLVMBuildRet(Builder, Val) -> Val;
    LLVMBuildAggregateRet(Builder, *mut Val, UInt) -> Val;
    LLVMBuildBr(Builder, Bb) -> Val;
    LLVMBuildCondBr(Builder, Val, Bb, Bb) -> Val;
    LLVMBuildSwitch(Builder, Val, Bb, UInt) -> Val;
    LLVMAddCase(Val, Val, Bb);
    LLVMBuildUnreachable(Builder) -> Val;
    LLVMBuildBinOp(Builder, UInt, Val, Val, Str) -> Val;
    LLVMBuildICmp(Builder, UInt, Val, Val, Str) -> Val;
    LLVMBuildFCmp(Builder, UInt, Val, Val, Str) -> Val;
    LLVMBuildFNeg(Builder, Val, Str) -> Val;
    LLVMBuildSelect(Builder, Val, Val, Val, Str) -> Val;
    LLVMBuildCast(Builder, UInt, Val, Ty, Str) -> Val;
    LLVMBuildLoad2(Builder, Ty, Val, Str) -> Val;
    LLVMBuildStore(Builder, Val, Val) -> Val;
    LLVMSetAlignment(Val, UInt);
    LLVMBuildCall2(Builder, Ty, Val, *mut Val, UInt, Str) -> Val;
    LLVMBuildExtractValue(Builder, Val, UInt, Str) -> Val;
    LLVMBuildInsertElement(Builder, Val, Val, Val, Str) -> Val;
    LLVMBuildExtractElement(Builder, Val, Val, Str) -> Val;
    LLVMBuildShuffleVector(Builder, Val, Val, Val, Str) -> Val;
    LLVMBuildAtomicRMW(Builder, UInt, Val, Val, UInt, Int) -> Val;
    LLVMBuildAtomicCmpXchg(Builder, Val, Val, Val, UInt, UInt, Int) -> Val;
    LLVMVerifyModule(Mod, UInt, *mut Message) -> Int;
    LLVMDisposeMessage(Message);
    LLVMPrintModuleToString(Mod) -> Message;
    LLVMWriteBitcodeToMemoryBuffer(Mod) -> Buffer;
    LLVMGetBufferStart(Buffer) -> Str;
    LLVMGetBufferSize(Buffer) -> usize;
    LLVMDisposeMemoryBuffer(Buffer);
    LLVMCreateMemoryBufferWithMemoryRange(Str, usize, Str, Int) -> Buffer;
    LLVMGetBitcodeModuleInContext2(Context, Buffer, *mut Mod) -> Int;
    LLVMIsMultithreaded() -> Int;
    LLVMParseBitcodeInContext(Context, Buffer, *mut Mod, *mut Message) -> Int;
    LLVMCreatePassBuilderOptions() -> Options;
    LLVMDisposePassBuilderOptions(Options);
    LLVMParseCommandLineOptions(Int, *const Str, Str);
    LLVMRunPasses(Mod, Str, Machine, Options) -> Error;
    LLVMGetErrorMessage(Error) -> Message;
    LLVMDisposeErrorMessage(Message);
    LLVMLinkInMCJIT();
    LLVMCreateJITCompilerForModule(*mut Engine, Mod, UInt, *mut Message) -> Int;
    LLVMGetFunctionAddress(Engine, Str) -> u64;
    LLVMDisposeExecutionEngine(Engine);
    LLVMGetVersion(*mut UInt, *mut UInt, *mut UInt);
    LLVMGetDefaultTargetTriple() -> Message;
    LLVMGetTarget(Mod) -> Str;
    LLVMNormalizeTargetTriple(Str) -> Message;
    LLVMGetTargetFromTriple(Str, *mut Target, *mut Message) -> Int;
    LLVMCreateTargetMachine(Target, Str, Str, Str, UInt, UInt, UInt) -> Machine;
    LLVMDisposeTargetMachine(Machine);
    LLVMSetTarget(Mod, Str);
    LLVMCreateTargetDataLayout(Machine) -> Layout;
    LLVMSetModuleDataLayout(Mod, Layout);
    LLVMDisposeTargetData(Layout);
    LLVMPointerSize(Layout) -> UInt;
    LLVMGetModuleDataLayout(Mod) -> Layout;
    LLVMByteOrder(Layout) -> Int;
    LLVMTargetMachineEmitToMemoryBuffer(Machine, Mod, UInt, *mut Message, *mut Buffer) -> Int;
}

pub(super) fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| load().inspect(set_options)).as_ref().map_err(Clone::clone)
}

/// The vectorizer of straight code and the code generator would join the two halves of a value into one load and
/// store. Most values were just written in two stores, which no processor forwards to one load, so every such
/// copy would wait until both are in the cache.
fn set_options(api: &Api) {
    let options = [c"lumen", c"-combiner-store-merging=false", c"-vectorize-slp=false", c"-disable-vector-combine"].map(CStr::as_ptr);
    #[cfg(feature = "fast-codegen")]
    let options = {
        let (mut major, mut minor, mut patch) = (0, 0, 0);
        // SAFETY: the three pointers are live and distinct.
        unsafe { (api.LLVMGetVersion)(&mut major, &mut minor, &mut patch) };
        let mut args = options.to_vec();
        // These machine passes repeatedly walk all uses of common frame
        // addresses or all predecessors of shared exits. IR optimization
        // has already numbered expressions and simplified branches.
        // Backend options are not stable across LLVM major versions.
        if major == 22 {
            args.extend([c"-disable-machine-cse", c"-disable-machine-sink",
                c"-disable-branch-fold", c"-branch-fold-placement=false",
                c"-enable-misched=false", c"-disable-postra-machine-sink",
                c"-disable-postra-machine-licm", c"-disable-peephole",
                // Keep both machine schedulers off. LLVM can enable the
                // post-allocation scheduler independently on Apple CPUs.
                c"-enable-post-misched=false", c"-disable-machine-licm",
                // Limit the greedy allocator's search for split regions
                // through high fan-in control flow and shared exits.
                c"-grow-region-complexity-budget=512"].map(CStr::as_ptr));
        }
        args
    };
    // SAFETY: called once, before anything else uses the library.
    unsafe { (api.LLVMParseCommandLineOptions)(options.len() as Int, options.as_ptr(), std::ptr::null()) };
}

fn load() -> Result<Api, String> {
    if let Ok(path) = std::env::var("LUMEN_LLVM_LIB") {
        return Api::open(&path).map_err(|e| format!("loading LLVM from {path}: {e}"));
    }
    let mut names = vec![lumen_os::dynlib::platform_file_name(if cfg!(windows) {
        "LLVM-C"
    } else {
        "LLVM"
    })];
    if cfg!(target_os = "linux") {
        for version in (17..=24).rev() {
            names.push(format!("libLLVM.so.{version}.1"));
            names.push(format!("libLLVM-{version}.so.1"));
            names.push(format!("libLLVM-{version}.so"));
        }
    }
    let mut first = None;
    for name in names {
        match Api::open(&name) {
            Ok(api) => return Ok(api),
            Err(error) => {
                first.get_or_insert(error);
            }
        }
    }
    Err(format!(
        "LLVM unavailable ({}). Set LUMEN_LLVM_LIB to the path of the LLVM C shared library",
        first.unwrap()
    ))
}

// SAFETY: only called on a message returned to the caller by the LLVM C API.
pub(super) unsafe fn message(api: &Api, ptr: Message) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let text = CStr::from_ptr(ptr).to_string_lossy().into_owned();
    (api.LLVMDisposeMessage)(ptr);
    text
}

// Numeric discriminants are part of the stable llvm-c/Core.h ABI.
pub(super) mod op {
    pub const ADD: u32 = 8;
    pub const FADD: u32 = 9;
    pub const SUB: u32 = 10;
    pub const FSUB: u32 = 11;
    pub const MUL: u32 = 12;
    pub const FMUL: u32 = 13;
    pub const UDIV: u32 = 14;
    pub const SDIV: u32 = 15;
    pub const FDIV: u32 = 16;
    pub const UREM: u32 = 17;
    pub const SREM: u32 = 18;
    pub const SHL: u32 = 20;
    pub const LSHR: u32 = 21;
    pub const ASHR: u32 = 22;
    pub const AND: u32 = 23;
    pub const OR: u32 = 24;
    pub const XOR: u32 = 25;
    pub const TRUNC: u32 = 30;
    pub const ZEXT: u32 = 31;
    pub const SEXT: u32 = 32;
    pub const FPTOUI: u32 = 33;
    pub const FPTOSI: u32 = 34;
    pub const UITOFP: u32 = 35;
    pub const SITOFP: u32 = 36;
    pub const FPTRUNC: u32 = 37;
    pub const FPEXT: u32 = 38;
    pub const PTRTOINT: u32 = 39;
    pub const INTTOPTR: u32 = 40;
    pub const BITCAST: u32 = 41;
}
